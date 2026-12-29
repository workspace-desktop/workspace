// Run with dbus-run-session -- gjs -m workspace-bar/tests/agent-workspaces.test.gjs.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';
import { enable, appName, elapsed } from '../extensions/agent-workspaces@workspace/extension.js';
import { barPlacements, extHide } from '../items.js';

function check(value, message) {
    if (!value) throw new Error(message);
}
const uuid = 'agent-workspaces@workspace';
const top = { mode: 'bar', edge: 'top', autoMount: false, items: [] };
check(barPlacements(top)[0]?.uuid === uuid && !top.items.length, 'Default leaves the layout untouched');
check(!barPlacements({ ...top, mode: 'dock' }).length, 'Leave docks alone');
const items = extHide([], { uuid, currentSlot: 'start', currentOrder: 10 });
check(barPlacements({ ...top, items }) === items && !items[0].enabled, 'Remember an editor removal');
check(elapsed(62) === '1m' && elapsed(3792) === '1h 3m', 'Format the age');
check(appName(new TextEncoder().encode('\x01org.test.Sam\u202eple\0')) === 'Sample', 'Strip direction overrides');

const server = GLib.find_program_in_path('gtk4-broadwayd');
if (!server) System.exit(77);
const tmp = GLib.dir_make_tmp('aw-XXXXXX');
const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
launcher.setenv('XDG_RUNTIME_DIR', tmp, true);
// GTK still writes to the daemon while gjs ends, and exits with an error when it
// is gone. So the daemon ends after this process and not before.
launcher.spawnv(['setpriv', '--pdeathsig', 'TERM', server, '--unixsocket', tmp + '/socket', ':57']);
const wait = ms => new Promise(resolve => GLib.timeout_add(0, ms, () => { resolve(); return false; }));
async function until(test) {
    for (let i = 0; i < 500 && !test(); i++) await wait(20);
}
try {
    await until(() => GLib.file_test(tmp + '/broadway58.socket', GLib.FileTest.EXISTS));
    GLib.setenv('GDK_BACKEND', 'broadway', true);
    GLib.setenv('BROADWAY_DISPLAY', ':57', true);
    GLib.setenv('XDG_RUNTIME_DIR', tmp, true);
    const { default: Gtk } = await import('gi://Gtk?version=4.0');
    const { default: Gdk } = await import('gi://Gdk?version=4.0');
    Gtk.init();
    const bus = Gio.DBus.session;
    const data = Gio.File.new_for_path(tmp + '/data');
    let rows = [];
    let reads = 0;
    let watched = '';
    let stops = 0;
    const darkCalls = [];
    let darkFails = 0;
    let previews = 0;
    let subscribed = 0;
    let peer = null;
    let lock = { enabled: true, locked: false, user: false, game: null, runs: 1 };
    const address = Gio.UnixSocketAddress.new(tmp + '/feed');
    const socket = () => Gio.Socket.new(Gio.SocketFamily.UNIX, Gio.SocketType.STREAM, Gio.SocketProtocol.DEFAULT);
    const listener = socket();
    listener.bind(address, false);
    listener.listen();
    const service = Gio.DBusExportedObject.wrapJSObject(`<node><interface name="org.workspacedesktop.AgentWorkspaces1">
        <method name="Request"><arg type="s" direction="in"/><arg type="s" direction="in"/>
        <arg type="s" direction="in"/><arg type="h" direction="out"/></method>
        <signal name="Changed"/></interface></node>`, {
        RequestAsync([action, id], invocation) {
            if (action === 'status') reads++;
            if (action === 'watch') watched = id;
            if (action === 'stop') stops++;
            if (action === 'work-dark' || action === 'pause-dark') {
                darkCalls.push(`${action} ${id}`);
                if (darkFails && darkFails--) {
                    invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed', 'UnknownRun');
                    return;
                }
            }
            if (action === 'lock' || action === 'unlock') lock = { ...lock, locked: action === 'lock', user: action === 'lock' };
            if (action === 'preview' && ++previews === 2) {
                invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed', 'Unavailable');
                return;
            }
            const list = new Gio.UnixFDList();
            if (action === 'subscribe' && !subscribed++) {
                invocation.return_dbus_error('org.freedesktop.DBus.Error.TimedOut', 'Busy');
                return;
            }
            if (action === 'subscribe') {
                const end = socket();
                end.connect(address, null);
                peer = listener.accept(null);
                list.append(end.get_fd());
                end.close();
                peer.send(new Uint8Array([1]), null);
            } else {
                const pixels = new Uint8Array(256 + 480 * 270 * 4);
                pixels[0] = 1;
                // Replacing a file waits for the drive, which can take seconds on a
                // busy computer. A new one does not.
                if (data.query_exists(null)) data.delete(null);
                GLib.file_set_contents(data.get_path(), action === 'preview' ? pixels : JSON.stringify(action === 'lock-state' ? lock : rows));
                const input = data.read(null);
                list.append(input.get_fd());
                input.close(null);
            }
            invocation.return_value_with_unix_fd_list(new GLib.Variant('(h)', [0]), list);
        },
    });
    service.export(bus, '/org/workspacedesktop/AgentWorkspaces');
    const name = Gio.bus_own_name_on_connection(bus, 'org.workspacedesktop.Core', Gio.BusNameOwnerFlags.DO_NOT_QUEUE, null, null);
    await wait(80);
    let cleanup;
    const win = new Gtk.Window();
    const root = enable({
        Gtk, Gdk, Gio, GLib, core: win, barSize: 32, barEdge: 'top',
        connect: (o, sig, cb) => o.connect(sig, cb), logError,
        timeoutAddSeconds: (s, cb) => GLib.timeout_add(0, s * 50, cb),
        timeoutRemove: id => GLib.source_remove(id),
        onCleanup: cb => { cleanup = cb; }, onBarChanged() {},
    });
    win.set_child(root);
    win.present();
    await until(() => reads === 1);
    check(!root.visible && reads === 1, 'No runs take no space');
    rows = [{ id: 'a', number: 1, age: 30, w: 480, h: 270, state: 'live', dark: true }];
    service.emit_signal('Changed', null);
    await until(() => root.visible);
    const button = root.get_first_child();
    check(root.visible && button instanceof Gtk.Button && button.focusable && !button.has_tooltip, 'One accessible preview');
    const lockButton = button.get_next_sibling();
    await until(() => lockButton.get_tooltip_text() === 'Lock AI workspaces');
    lockButton.emit('clicked');
    await until(() => lock.locked && lockButton.icon_name === 'changes-prevent-symbolic');
    check(lock.user && lockButton.get_tooltip_text() === 'Locked. Click to unlock AI workspaces.', 'The bar locks');
    const dot = button.get_child().get_last_child();
    check(dot.has_css_class('idle') && !dot.has_css_class('working'), 'A frozen run does not look busy');
    lock = { ...lock, user: false, game: 'Horizon' };
    service.emit_signal('Changed', null);
    await until(() => lockButton.get_tooltip_text().includes('Horizon'));
    check(lockButton.get_tooltip_text() === 'Locked while Horizon is open. Click to unlock AI workspaces.', 'Name the game');
    lockButton.emit('clicked');
    await until(() => !lock.locked && lockButton.icon_name === 'changes-allow-symbolic');
    check(!lock.locked, 'The bar unlocks');
    reads = 2;
    const image = button.get_child().get_first_child().get_next_sibling();
    await until(() => image.get_paintable());
    check(image.get_paintable()?.get_width() === 480 && subscribed === 2, 'Live preview reached the picture on the second try');
    button.emit('clicked');
    await until(() => watched);
    check(watched === 'a' && reads === 2, 'Click watches the selected run without polling');
    const first = image.get_paintable();
    // The second preview goes away between the notification and the read.
    peer.send(new Uint8Array([1]), null);
    await until(() => previews === 2);
    check(previews === 2 && image.get_paintable() === first, 'Keep the last preview while hidden');
    peer.send(new Uint8Array([1]), null);
    await until(() => previews === 3 && image.get_paintable() !== first);
    check(image.get_paintable() && image.get_paintable() !== first, 'Resume on the same connection');

    const controllers = button.observe_controllers();
    const keys = Array.from({ length: controllers.get_n_items() }, (_, i) => controllers.get_item(i))
        .find(c => c instanceof Gtk.EventControllerKey);
    const press = () => keys.emit('key-pressed', Gdk.KEY_Delete, 119, 0);
    const release = () => keys.emit('key-released', Gdk.KEY_Delete, 119, 0);

    // The popup changes one run while the screen is off.
    keys.emit('key-pressed', Gdk.KEY_Down, 116, 0);
    let pop = null;
    for (let c = root.get_first_child(); c; c = c.get_next_sibling()) if (c instanceof Gtk.Popover) pop = c;
    const find = (w, type) => {
        if (w instanceof type) return w;
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            const hit = find(c, type);
            if (hit) return hit;
        }
        return null;
    };
    const darkSwitch = find(pop, Gtk.Switch);
    check(darkSwitch?.get_active() === true, 'The popup shows that the run works while the screen is off');
    darkSwitch.set_active(false);
    await until(() => darkCalls.length === 1);
    check(darkCalls[0] === 'pause-dark a', 'Turning it off asks the Core to let the run wait');
    rows = [{ ...rows[0], dark: false }];
    let before = reads;
    service.emit_signal('Changed', null);
    await until(() => reads > before);
    await wait(200);
    check(!darkSwitch.get_active() && darkCalls.length === 1, 'A refresh keeps the choice and asks nothing');
    darkSwitch.set_active(true);
    await until(() => darkCalls.length === 2);
    check(darkCalls[1] === 'work-dark a', 'Turning it on lets the run work while the screen is off');
    rows = [{ ...rows[0], dark: true }];
    before = reads;
    darkFails = 2;
    darkSwitch.set_active(false);
    darkSwitch.set_active(true);
    await until(() => darkCalls.length === 4 && reads >= before + 2);
    await wait(200);
    check(darkSwitch.get_active(), 'After two failed changes the switch shows what the Core has');
    before = reads;
    rows = [{ ...rows[0], dark: null }];
    service.emit_signal('Changed', null);
    await until(() => reads > before);
    await wait(200);
    check(!darkSwitch.get_mapped(), 'A run of Voice always waits, so it has no switch');
    rows = [{ ...rows[0], dark: true }];
    keys.emit('key-pressed', Gdk.KEY_Escape, 9, 0);
    press();
    await wait(230);
    press();
    await wait(80);
    check(stops === 0, 'Holding Delete must not confirm a stop');
    release();
    press();
    release();
    await until(() => stops);
    check(stops === 1, 'Press Delete again to confirm');
    button.grab_focus();
    press();
    win.set_focus(null);
    button.grab_focus();
    press();
    release();
    await until(() => stops === 2);
    check(stops === 2, 'Accept Delete after its release went to another widget');
    rows = [];
    service.emit_signal('Changed', null);
    await until(() => !root.visible);
    check(!root.visible, 'Release space on stop');
    cleanup();
    service.unexport();
    Gio.bus_unown_name(name);
    win.destroy();
    peer.close();
    listener.close();
    print('Agent previews passed');
} finally {
    for (const file of ['data', 'feed', 'socket', 'broadway58.socket']) {
        const path = Gio.File.new_for_path(tmp + '/' + file);
        if (path.query_exists(null)) path.delete(null);
    }
    Gio.File.new_for_path(tmp).delete(null);
}
System.exit(0);
