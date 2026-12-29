// A made-up Core on the bus this process is connected to, for tests and pictures
// of the State page. `state` can change at any time and the next read gives it.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const ROOT = '/org/workspacedesktop';
const served = []; // an exported object that nothing refers to is collected, and its service gone

/** Export `methods` as one interface with string replies and `props` as {name: [type, () => value]}. */
function serve(path, iface, methods, props = {}) {
    const xml = `<node><interface name="${iface}">${
        Object.keys(methods).map((m) => `<method name="${m}"><arg type="s" direction="out"/></method>`).join('')
    }${Object.entries(props).map(([p, [type]]) => `<property name="${p}" type="${type}" access="read"/>`).join('')}</interface></node>`;
    const impl = { ...methods };
    for (const [name, [type, get]] of Object.entries(props)) {
        Object.defineProperty(impl, name, { get: () => (type.includes('v') ? new GLib.Variant(type, get()) : get()) });
    }
    const object = Gio.DBusExportedObject.wrapJSObject(xml, impl);
    object.export(Gio.DBus.session, path);
    served.push(object);
}

const own = (name) => new Promise((resolve, reject) => {
    Gio.bus_own_name(Gio.BusType.SESSION, name, Gio.BusNameOwnerFlags.NONE, null, () => resolve(), () => reject(new Error(`${name} is taken`)));
});

/** Serve Bar1 or Grid1 with the JSON `snapshot` returns. */
export async function serveInspect(part, snapshot) {
    serve(`${ROOT}/${part}`, `org.workspacedesktop.${part}1`, { Inspect: () => JSON.stringify(snapshot()) });
    await own(`org.workspacedesktop.${part}`);
}

export async function serveCore(state) {
    serve(`${ROOT}/Diagnostics`, 'org.workspacedesktop.Diagnostics1', { GetStats: () => JSON.stringify(state.stats) });
    serve(`${ROOT}/Outputs`, 'org.workspacedesktop.Outputs1', { GetState: () => JSON.stringify(state.outputs) });
    serve(`${ROOT}/Core`, 'org.workspacedesktop.Core1', {}, {
        BlurActive: ['b', () => true],
        Panels: ['as', () => []],
        NightLight: ['s', () => '{}'],
        IdleStatus: ['(sbsb)', () => ['', true, '', false]],
    });
    serve(`${ROOT}/Overview`, 'org.workspacedesktop.Overview1', {}, { State: ['u', () => 0] });
    serve(`${ROOT}/Workspaces`, 'org.workspacedesktop.Workspaces1', {}, {
        WorkspaceCount: ['u', () => 3],
        ActiveWorkspace: ['u', () => 1],
        Policy: ['s', () => 'dynamic'],
        Layouts: ['s', () => '{}'],
    });
    serve(`${ROOT}/Windows`, 'org.workspacedesktop.Windows1', {}, {
        Windows: ['aa{sv}', () => state.windows.map((w, i) => ({
            id: GLib.Variant.new_uint64(i + 1),
            app_id: GLib.Variant.new_string(w.app),
            title: GLib.Variant.new_string(w.title),
            workspace: GLib.Variant.new_uint32(1),
            output: GLib.Variant.new_string('DP-1'),
            geometry: new GLib.Variant('(iiii)', [8, 40, 1264, 1392]),
            states: new GLib.Variant('as', w.focused ? ['activated'] : []),
            focused: GLib.Variant.new_boolean(!!w.focused),
            pid: GLib.Variant.new_uint32(4000 + i),
        }))],
    });
    await own('org.workspacedesktop.Core');
}
