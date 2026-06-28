#!/usr/bin/env -S gjs -m
//
// the-bar — M0 proof-of-concept top bar.
// GJS + GTK4 + gtk4-layer-shell, talking to the Core over D-Bus.
//
// Run pointed at the Core's Wayland socket:
//   WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland gjs -m bar.js
//
// Proves: GTK4 rendering in a layer surface, layer-shell anchoring + exclusive
// zone, and BOTH D-Bus directions (read GetSnapshot/ActiveChanged, write Activate).

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import LayerShell from 'gi://Gtk4LayerShell';
import system from 'system';

const BUS_NAME = 'org.theshell.Core';
const CORE_PATH = '/org/theshell/Core';
const WS_PATH = '/org/theshell/Workspaces';

const CoreIface = `
<node>
  <interface name="org.theshell.Core1">
    <method name="GetSnapshot">
      <arg type="a{sv}" direction="out" name="state"/>
    </method>
    <signal name="Ready"/>
  </interface>
</node>`;

const WorkspacesIface = `
<node>
  <interface name="org.theshell.Workspaces1">
    <method name="Activate">
      <arg type="u" direction="in" name="id"/>
    </method>
    <method name="SetLayout">
      <arg type="u" direction="in" name="workspace"/>
      <arg type="s" direction="in" name="mode"/>
    </method>
    <signal name="ActiveChanged">
      <arg type="u" name="id"/>
    </signal>
    <property name="ActiveWorkspace" type="u" access="read"/>
  </interface>
</node>`;

// Windowing modes the gear-menu offers, mapped to the Core's SetLayout strings.
// (Mixed is always BSP for now; "Mixed (Rows)" lands once the Core's Mixed layout
// takes a tiling strategy.)
const MODES = [
    ['Tiling — BSP', 'tiled'],
    ['Tiling — Rows', 'rows'],
    ['Mixed', 'mixed'],
    ['Floating', 'floating'],
];

const CoreProxy = Gio.DBusProxy.makeProxyWrapper(CoreIface);
const WorkspacesProxy = Gio.DBusProxy.makeProxyWrapper(WorkspacesIface);

const app = new Gtk.Application({ application_id: 'org.theshell.Bar' });

app.connect('activate', () => {
    // Fail fast if the compositor doesn't speak wlr-layer-shell.
    if (!LayerShell.is_supported()) {
        printerr('the-bar: FATAL — compositor does not support wlr-layer-shell');
        system.exit(1);
    }

    const win = new Gtk.ApplicationWindow({ application: app });

    // Layer-shell setup MUST happen before the window is realized/presented.
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, 'theshell-bar');
    LayerShell.set_layer(win, LayerShell.Layer.TOP);
    LayerShell.set_anchor(win, LayerShell.Edge.TOP, true);
    LayerShell.set_anchor(win, LayerShell.Edge.LEFT, true);
    LayerShell.set_anchor(win, LayerShell.Edge.RIGHT, true);
    LayerShell.set_anchor(win, LayerShell.Edge.BOTTOM, false);
    LayerShell.auto_exclusive_zone_enable(win);

    const bar = new Gtk.CenterBox({ margin_start: 8, margin_end: 8 });

    // --- Clock: no bus needed; proves GTK render + GLib main loop in a layer surface.
    const clock = new Gtk.Label({ label: '--:--:--' });
    const tick = () => {
        clock.label = GLib.DateTime.new_now_local().format('%H:%M:%S');
        return GLib.SOURCE_CONTINUE;
    };
    tick();
    GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, tick);
    bar.set_center_widget(clock);

    // --- Workspace indicator + switch button: proves bus read + write.
    const wsLabel = new Gtk.Label({ label: 'ws ?' });
    const nextBtn = new Gtk.Button({ label: 'next ws' });
    const left = new Gtk.Box({ spacing: 8 });
    left.append(wsLabel);
    left.append(nextBtn);
    bar.set_start_widget(left);

    let currentWs = 0;
    const setWs = (id) => { currentWs = id; wsLabel.label = `ws ${id}`; };

    // Seed the active-workspace label asynchronously so a slow Core can't block
    // the GTK main loop / first paint. Live updates arrive via ActiveChanged.
    const core = CoreProxy(Gio.DBus.session, BUS_NAME, CORE_PATH);
    core.GetSnapshotRemote((res, err) => {
        if (err) {
            logError(err, 'the-bar: GetSnapshot failed (Core not up yet?)');
            return;
        }
        const [snap] = res; // a{sv} -> { key: GLib.Variant }
        const active = snap['active_workspace'];
        // Check presence, not truthiness — workspace 0 is valid.
        if (active !== undefined) setWs(active.deepUnpack());
    });

    const ws = WorkspacesProxy(Gio.DBus.session, BUS_NAME, WS_PATH);
    ws.connectSignal('ActiveChanged', (_proxy, _sender, [id]) => setWs(id));
    nextBtn.connect('clicked', () => {
        ws.ActivateRemote(currentWs + 1, (_res, err) => {
            if (err) logError(err, 'the-bar: Activate failed');
        });
    });

    // --- Settings gear (right edge): a popover to set the current workspace's
    // windowing mode by mouse, mirroring the Super+T/M/G keys.
    const settingsBtn = new Gtk.MenuButton({ icon_name: 'preferences-system-symbolic' });
    const popover = new Gtk.Popover();
    const menu = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 2,
        margin_top: 6,
        margin_bottom: 6,
        margin_start: 6,
        margin_end: 6,
    });
    const heading = new Gtk.Label({ label: 'Windowing mode', xalign: 0 });
    heading.add_css_class('dim-label');
    menu.append(heading);
    for (const [label, mode] of MODES) {
        const item = new Gtk.Button({ label, has_frame: false });
        item.get_child().set_halign(Gtk.Align.START);
        item.connect('clicked', () => {
            ws.SetLayoutRemote(currentWs, mode, (_res, err) => {
                if (err) logError(err, `the-bar: SetLayout(${mode}) failed`);
            });
            popover.popdown();
        });
        menu.append(item);
    }
    popover.set_child(menu);
    settingsBtn.set_popover(popover);
    bar.set_end_widget(settingsBtn);

    win.set_child(bar);
    win.present();
});

app.run([system.programInvocationName, ...system.programArgs]);
