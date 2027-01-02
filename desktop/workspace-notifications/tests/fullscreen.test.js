// When the daemon mutes a notification over a fullscreen window, asked of a fake Core.
// On a private bus only: it claims the Core's name.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import { askCovered, coversNotifications } from '../fullscreen.js';

let failed = 0;
function check(name, passed) {
    print(`${passed ? 'ok' : 'FAIL'} - ${name}`);
    if (!passed) failed++;
}

const screens = [{ name: 'DP-1', primary: false }, { name: 'DP-2', primary: true }];
const film = { workspace: 1, output: 'DP-2', states: ['fullscreen'] };
const covers = (window, workspace = 1) => coversNotifications([window], workspace, screens);
check('a fullscreen window on the main screen covers notifications', covers(film));
check('one on another screen or workspace, a minimized one and a maximized one do not',
    !covers({ ...film, output: 'DP-1' }) && !covers(film, 0) &&
    !covers({ ...film, states: ['fullscreen', 'minimized'] }) && !covers({ ...film, states: ['maximized'] }));

const bus = Gio.DBus.session;
const ask = () => {
    const loop = new GLib.MainLoop(null, false);
    let covered;
    askCovered(bus, (answer) => { covered = answer; loop.quit(); });
    loop.run();
    return covered;
};
check('without a Core nothing covers them', ask() === false);

let states = ['fullscreen'];
let overview = 0;
const fake = (path, xml, impl) => Gio.DBusExportedObject
    .wrapJSObject(`<node><interface name="org.workspacedesktop.${path}1">${xml}</interface></node>`, impl)
    .export(bus, `/org/workspacedesktop/${path}`);
fake('Windows', '<property name="Windows" type="aa{sv}" access="read"/>', {
    get Windows() {
        return [{
            workspace: new GLib.Variant('u', 1), output: new GLib.Variant('s', 'DP-2'),
            states: new GLib.Variant('as', states),
        }];
    },
});
fake('Workspaces', '<property name="ActiveWorkspace" type="u" access="read"/>', { ActiveWorkspace: 1 });
fake('Overview', '<property name="State" type="u" access="read"/>', { get State() { return overview; } });
fake('Outputs', '<method name="GetState"><arg type="s" direction="out"/></method>', {
    GetState: () => JSON.stringify({ outputs: screens }),
});
const owned = new GLib.MainLoop(null, false);
Gio.bus_own_name_on_connection(bus, 'org.workspacedesktop.Core', Gio.BusNameOwnerFlags.NONE,
    () => owned.quit(), () => owned.quit());
owned.run();

check('the Core\'s fullscreen window covers them', ask() === true);
overview = 1;
check('not while the overview is open, where they show', ask() === false);
overview = 0;
states = ['tiled'];
check('a tiled one does not', ask() === false);

System.exit(failed ? 1 : 0);
