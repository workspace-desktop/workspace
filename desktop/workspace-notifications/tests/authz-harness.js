#!/usr/bin/env -S gjs -m
// Test harness for authz.js: owns a name on the (private, see authz.test.sh)
// session bus and answers Probe with "ok" for a shell caller, AccessDenied for
// anything else — the same shape the daemon's guarded methods use.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { isShellCaller, shellScripts } from '../authz.js';

const XML = `
<node><interface name="org.workspacedesktop.AuthzTest">
  <method name="Probe"><arg type="s" direction="out" name="verdict"/></method>
</interface></node>`;

const impl = Gio.DBusExportedObject.wrapJSObject(XML, {
    ProbeAsync(params, invocation) {
        const sender = invocation.get_sender();
        if (!isShellCaller(sender)) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied', 'not a shell component');
            return;
        }
        invocation.return_value(new GLib.Variant('(s)', ['ok']));
    },
});

const loop = new GLib.MainLoop(null, false);
Gio.bus_own_name(Gio.BusType.SESSION, 'org.workspacedesktop.NotificationsAuthzTest', Gio.BusNameOwnerFlags.NONE,
    (conn) => impl.export(conn, '/test'),
    () => print(`READY accepting ${shellScripts().join(' ')}`),
    () => { printerr('name lost'); loop.quit(); });
loop.run();
