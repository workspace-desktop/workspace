#!/usr/bin/env -S gjs -m
//
// the-bar — top bar for the Workspace shell.
//
// GJS + GTK4 + gtk4-layer-shell. This file is now a THIN HOST: it sets up the
// layer-shell window with three persistent slot boxes (start / center / end), builds
// the shared the-core D-Bus proxies once, and hands them to the ExtensionHost. Every
// actual bar item (clock, workspace switcher, settings gear) is a disk-loaded,
// hot-reloadable extension under extensions/ — see extensions.js + EXTENSIONS.md.
//
// Run pointed at the Core's Wayland socket:
//   WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland gjs -m bar.js

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import LayerShell from 'gi://Gtk4LayerShell';
import system from 'system';

import { ExtensionHost } from './extensions.js';
import { loadConfig } from './config.js';

// the-bar's own dir, so config.js can resolve the in-tree default regardless of CWD.
const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());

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

const CoreProxy = Gio.DBusProxy.makeProxyWrapper(CoreIface);
const WorkspacesProxy = Gio.DBusProxy.makeProxyWrapper(WorkspacesIface);

const app = new Gtk.Application({ application_id: 'org.theshell.Bar' });

app.connect('activate', () => {
    // Fail fast if the compositor doesn't speak wlr-layer-shell.
    if (!LayerShell.is_supported()) {
        printerr('the-bar: FATAL — compositor does not support wlr-layer-shell');
        system.exit(1);
    }

    // Load the shell config (bars/panels). Always succeeds — falls back to a single top
    // bar. For now we still build the one hardcoded top bar below; a later change makes
    // this drive one layer-shell surface per configured bar.
    const config = loadConfig(SELF_DIR);
    log(`the-bar: config has ${config.bars.length} bar(s): ${config.bars.map((b) => b.id).join(', ')}`);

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

    // Three persistent slot boxes, set on the CenterBox ONCE. The host mounts each
    // extension's widget into the box for its declared position; nothing else rebuilds
    // these, so reloading one item never disturbs the others.
    const bar = new Gtk.CenterBox({ margin_start: 8, margin_end: 8 });
    // Pin a deterministic bar height. Extensions load ASYNC (after present), so at first
    // paint the slots are empty; without a floor GTK falls back to its ~200px default
    // window size and the bar balloons. A fixed minimum keeps the bar a thin strip
    // regardless of load timing (taller content can still grow it).
    const BAR_HEIGHT = 32;
    bar.set_size_request(-1, BAR_HEIGHT);
    const slots = {
        start: new Gtk.Box({ spacing: 8 }),
        center: new Gtk.Box({ spacing: 8 }),
        end: new Gtk.Box({ spacing: 8 }),
    };
    bar.set_start_widget(slots.start);
    bar.set_center_widget(slots.center);
    bar.set_end_widget(slots.end);

    // Shared D-Bus proxies, built once and reused by every extension via ctx.
    const core = CoreProxy(Gio.DBus.session, BUS_NAME, CORE_PATH);
    const ws = WorkspacesProxy(Gio.DBus.session, BUS_NAME, WS_PATH);

    const host = new ExtensionHost({ slots, core, ws });
    host.start();

    win.set_child(bar);
    win.present();
});

app.run([system.programInvocationName, ...system.programArgs]);
