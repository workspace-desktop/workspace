#!/usr/bin/env -S gjs -m
//
// A tiny, dependency-free xdg-shell test client for the Core. Opens a normal
// GTK4 window and stays until closed — use it to eyeball that real apps display,
// take input, and are kept below the bar's exclusive zone.
//
//   WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland GSK_RENDERER=gl \
//     gjs -m desktop/test-client.js
//
import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import system from 'system';

// NON_UNIQUE so a second instance opens its own window under the Core instead of
// remoting activation to the first process.
const app = new Gtk.Application({
    application_id: 'org.workspacedesktop.TestClient',
    flags: Gio.ApplicationFlags.NON_UNIQUE,
});
app.connect('activate', () => {
    const win = new Gtk.ApplicationWindow({ application: app, title: 'workspace-core test client' });
    win.set_default_size(480, 320);
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 24, margin_bottom: 24, margin_start: 24, margin_end: 24,
    });
    box.append(new Gtk.Label({ label: 'xdg-shell window under workspace-core ✓' }));
    box.append(new Gtk.Entry({ placeholder_text: 'type here to test keyboard input' }));
    box.append(new Gtk.Button({ label: 'a button to test pointer input' }));
    win.set_child(box);
    win.present();
});
app.run([system.programInvocationName, ...system.programArgs]);
