import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

export function privateBuses() {
    const root = GLib.getenv('WORKSPACE_TEST_ROOT');
    if (!root || !/^\/tmp\/workspace-settings-[a-z0-9_]+$/.test(root))
        throw new Error('Run this test through tests/private-buses.py');
    const guids = ['SYSTEM', 'SESSION'].map((name) => {
        const address = GLib.getenv(`DBUS_${name}_BUS_ADDRESS`);
        const guid = GLib.getenv(`WORKSPACE_TEST_${name}_GUID`);
        const endpoint = `unix:path=${root}/${name.toLowerCase()}.sock`;
        if (!guid || !/^[0-9a-f]{32}$/.test(guid) || (address !== endpoint && address !== `${endpoint},guid=${guid}`))
            throw new Error(`The fixture did not set a private ${name.toLowerCase()} bus address and GUID`);
        return guid;
    });
    if (guids[0] === guids[1]) throw new Error('Expected two distinct private buses');
    const system = Gio.DBus.system;
    const session = Gio.DBus.session;
    if (system.get_guid() !== guids[0] || session.get_guid() !== guids[1])
        throw new Error('GJS connected to a bus outside the fixture');
    return { system, session };
}
