// Multitasking — workspaces and window-layout policy, live over the Core's
// Workspaces1 bus interface. Each workspace has its own layout mode (the
// mouse-driven mixed tiling is the shell's signature); switching here is the
// same call the Super+T/M/G keys make.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, comboRow, row, dim, plannedRow } from '../lib/widgets.js';

const LAYOUTS = ['mixed', 'tiled', 'rows', 'monocle', 'spiral', 'dwindle', 'floating'];
const LAYOUT_LABELS = [
    'Mixed (float + tile zones)',
    'Tiled (BSP)',
    'Rows',
    'Monocle (one at a time)',
    'Spiral',
    'Dwindle',
    'Floating',
];

function build(ctx) {
    const { widget, box } = page('Multitasking',
        'Each workspace keeps its own window layout. Tap Super for the overview, double-tap for the app grid.');

    const status = dim('Connecting to the compositor…');
    box.append(status);

    let proxy = null;
    const wsCard = group('Workspaces', []);
    box.append(wsCard);

    const rebuild = (active) => {
        const card = wsCard._card;
        let child = card.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            card.remove(child);
            child = next;
        }
        // M0: four fixed workspaces. Layout PER WORKSPACE via SetLayout; the
        // bus has no layout READ yet, so dropdowns start unset ("—") and only
        // reflect what the user picks here. (Live read is on the bus roadmap.)
        for (let ws = 0; ws < 4; ws++) {
            const label = ws === active ? `Workspace ${ws + 1} — active` : `Workspace ${ws + 1}`;
            const dd = Gtk.DropDown.new_from_strings(['—', ...LAYOUT_LABELS]);
            dd.set_selected(0);
            dd.connect('notify::selected', () => {
                const idx = dd.get_selected();
                if (idx === 0 || !proxy) return;
                proxy.call('SetLayout', new GLib.Variant('(us)', [ws, LAYOUTS[idx - 1]]),
                    Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
                        try { p.call_finish(res); } catch (e) {
                            status.set_label(`Could not set layout: ${e.message}`);
                        }
                    });
            });
            const go = new Gtk.Button({ label: 'Switch To' });
            go.add_css_class('flat');
            go.connect('clicked', () => {
                if (!proxy) return;
                proxy.call('Activate', new GLib.Variant('(u)', [ws]),
                    Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
                        try { p.call_finish(res); } catch (e) { /* logged by the Core */ }
                    });
            });
            const controls = new Gtk.Box({ spacing: 8 });
            controls.append(dd);
            controls.append(go);
            const r = row(label, 'Window layout', controls);
            if (card.get_first_child()) {
                const sep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
                sep.add_css_class('settings-row-sep');
                card.append(sep);
            }
            card.append(r);
        }
    };

    let destroyed = false;
    let signalId = 0;
    Gio.DBusProxy.new_for_bus(
        Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
        'org.theshell.Core', '/org/theshell/Workspaces', 'org.theshell.Workspaces1', null,
        (_s, res) => {
            try {
                if (destroyed) return;
                proxy = Gio.DBusProxy.new_for_bus_finish(res);
                const readActive = () => {
                    if (destroyed) return;
                    proxy.call('org.freedesktop.DBus.Properties.Get',
                        new GLib.Variant('(ss)', ['org.theshell.Workspaces1', 'ActiveWorkspace']),
                        Gio.DBusCallFlags.NONE, -1, null, (p, r2) => {
                            try {
                                const [v] = p.call_finish(r2).deep_unpack();
                                rebuild(v.deep_unpack());
                                status.set_label('Four fixed workspaces (dynamic workspaces are planned).');
                            } catch (e) {
                                rebuild(-1);
                                status.set_label('Workspace service unavailable — showing defaults.');
                            }
                        });
                };
                signalId = proxy.connect('g-signal', (_p, _sender, signal) => {
                    if (signal === 'ActiveChanged') readActive();
                });
                readActive();
            } catch (e) {
                rebuild(-1);
                status.set_label(`Workspace service unavailable: ${e.message}`);
            }
        });
    rebuild(-1);
    widget.connect('destroy', () => {
        destroyed = true;
        if (proxy && signalId) proxy.disconnect(signalId);
        proxy = null;
    });

    const hotCorner = new Gtk.Switch({ active: false });
    const edges = new Gtk.Switch({ active: true });
    box.append(group('Behaviour', [
        plannedRow('Hot corner', 'Open the overview by hitting the top-left corner', hotCorner),
        plannedRow('Active screen edges', 'Drag a window to an edge to tile it', edges),
    ]));

    box.append(dim('Dynamic workspaces (add/remove as you go) and per-workspace names are on the M6 roadmap.'));
    return widget;
}

export default {
    id: 'multitasking',
    title: 'Multitasking',
    icon: 'view-paged-symbolic',
    group: 'Display & Shell',
    keywords: ['workspace', 'tiling', 'layout', 'overview', 'windows', 'virtual desktop'],
    sections: [
        { title: "Workspace layout", keywords: ["tiling", "bsp", "floating", "mixed", "rows"] },
        { title: "Switch workspace", keywords: ["virtual desktop"] },
        { title: "Hot corner", keywords: ["overview"] },
        { title: "Active screen edges", keywords: ["edge tiling", "snap"] },
    ],
    build,
};
