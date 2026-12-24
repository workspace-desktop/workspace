// Headless check of notify.js against a fake org.freedesktop.Notifications daemon
// on a PRIVATE bus. Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/notify.test.gjs
// (never on the live session bus: it would take the real daemon's name).
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { sendNotification, closeNotification } from '../notify.js';
// A tiny fake org.freedesktop.Notifications daemon on this private bus.
const XML = `<node><interface name="org.freedesktop.Notifications">
<method name="Notify"><arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/><arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/></method>
<method name="CloseNotification"><arg type="u" direction="in"/></method>
<signal name="ActionInvoked"><arg type="u"/><arg type="s"/></signal>
<signal name="NotificationClosed"><arg type="u"/><arg type="u"/></signal></interface></node>`;
let closedIds = [];
const loop = new GLib.MainLoop(null, false);
const impl = { Notify() { return 7; }, CloseNotification(id) { closedIds.push(id); } };
const exported = Gio.DBusExportedObject.wrapJSObject(XML, impl);
Gio.DBus.session.own_name('org.freedesktop.Notifications', Gio.BusNameOwnerFlags.NONE, () => {
  exported.export(Gio.DBus.session, '/org/freedesktop/Notifications');
  let fired = 0;
  sendNotification({ summary: 't', body: 'b', actions: [{ key: 'go', label: 'Go' }], onAction: (k) => { fired++; print('  onAction', k); },
    onClose: (r) => print('  onClose', r) }).then((id) => {
      print('  id', id);
      // the daemon emits an action for this id
      exported.emit_signal('ActionInvoked', new GLib.Variant('(us)', [7, 'go']));
      GLib.timeout_add(0, 200, () => { print('  fired', fired, '(want 1)');
        closeNotification(7, ':9.999'); // wrong owner: must NOT close
        closeNotification(7, null);     // no owner given: closes
        GLib.timeout_add(0, 300, () => {
          const ok = fired === 1 && JSON.stringify(closedIds) === '[7]';
          print(ok ? 'notify.test.gjs: all assertions passed' : `notify.test.gjs: FAILED fired=${fired} closed=${JSON.stringify(closedIds)}`);
          loop.quit(); return false; });
        return false; });
    });
}, null, null);
loop.run();
