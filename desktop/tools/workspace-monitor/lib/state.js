// workspace-monitor/lib/state — what the compositor says it is doing, live: the
// window list (Windows1), the workspaces (Workspaces1) and the outputs (Outputs1),
// straight off the shell bus, refreshed on the Core's change signals.
//
// Poking at GObjects: for THIS app the GTK Inspector is one button away (below);
// for any GJS component, launch it with GTK_DEBUG=interactive and the same
// inspector attaches to that process — variables, CSS, the widget tree, all live.

import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

const BUS = 'org.workspacedesktop.Core';

// Asynchronous, always: a slow or wedged Core must not freeze the very window
// meant to diagnose it. Each reader resolves to plain data.
function call(path, iface, method, args, timeoutMs = 2000) {
    return new Promise((resolve, reject) => {
        Gio.DBus.session.call(BUS, path, iface, method, args, null, Gio.DBusCallFlags.NONE, timeoutMs, null, (conn, res) => {
            try { resolve(conn.call_finish(res)); } catch (e) { reject(e); }
        });
    });
}

export async function readWindows() {
    const v = await call('/org/workspacedesktop/Windows', 'org.freedesktop.DBus.Properties', 'Get', new GLib.Variant('(ss)', ['org.workspacedesktop.Windows1', 'Windows']));
    const [inner] = v.deep_unpack(); // (v)
    return inner.deep_unpack().map((w) => {
        const o = {};
        for (const [k, val] of Object.entries(w)) o[k] = val.deep_unpack();
        return o;
    });
}

export async function readWorkspaces() {
    const v = await call('/org/workspacedesktop/Workspaces', 'org.freedesktop.DBus.Properties', 'GetAll', new GLib.Variant('(s)', ['org.workspacedesktop.Workspaces1']));
    const [dict] = v.deep_unpack();
    const o = {};
    for (const [k, val] of Object.entries(dict)) o[k] = val.deep_unpack();
    return o;
}

export async function readOutputs() {
    const v = await call('/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', 'GetState', null);
    const [json] = v.deep_unpack();
    return JSON.parse(json);
}

function table(columns, rows) {
    const grid = new Gtk.Grid({ column_spacing: 14, row_spacing: 2, margin_start: 12, margin_end: 12 });
    grid.add_css_class('monitor-table');
    columns.forEach((c, i) => grid.attach(new Gtk.Label({ label: c, xalign: 0, css_classes: ['dim-label', 'monitor-th'] }), i, 0, 1, 1));
    rows.forEach((r, ri) => r.forEach((cell, ci) => {
        const l = new Gtk.Label({ label: String(cell ?? ''), xalign: 0, selectable: true, ellipsize: 3, max_width_chars: 48 });
        grid.attach(l, ci, ri + 1, 1, 1);
    }));
    return grid;
}

export const StateView = GObject.registerClass(
    class StateView extends Gtk.Box {
        _init() {
            super._init({ orientation: Gtk.Orientation.VERTICAL, spacing: 10, margin_top: 8, margin_bottom: 8 });
            const bar = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6, margin_start: 8, margin_end: 8 });
            const refresh = new Gtk.Button({ icon_name: 'view-refresh-symbolic', tooltip_text: 'Refresh now' });
            refresh.connect('clicked', () => this.refresh());
            bar.append(refresh);
            this.stamp = new Gtk.Label({ xalign: 0, css_classes: ['dim-label'], hexpand: true });
            bar.append(this.stamp);
            const inspector = new Gtk.Button({ label: 'GTK Inspector (this app)', tooltip_text: 'Live widget tree, CSS and GObject properties of the monitor itself. For another component: launch it with GTK_DEBUG=interactive.' });
            inspector.connect('clicked', () => Gtk.Window.set_interactive_debugging(true));
            bar.append(inspector);
            this.append(bar);

            this.content = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
            this.append(new Gtk.ScrolledWindow({ vexpand: true, child: this.content }));

            this.subs = [];
            for (const [path, iface, member] of [
                ['/org/workspacedesktop/Windows', 'org.workspacedesktop.Windows1', 'Changed'],
                ['/org/workspacedesktop/Windows', 'org.workspacedesktop.Windows1', 'FocusChanged'],
                ['/org/workspacedesktop/Workspaces', 'org.workspacedesktop.Workspaces1', 'ActiveChanged'],
                ['/org/workspacedesktop/Workspaces', 'org.workspacedesktop.Workspaces1', 'WorkspacesChanged'],
                ['/org/workspacedesktop/Workspaces', 'org.workspacedesktop.Workspaces1', 'LayoutsChanged'],
                ['/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', 'Changed'],
            ]) {
                this.subs.push(Gio.DBus.session.signal_subscribe(BUS, iface, member, path, null, Gio.DBusSignalFlags.NONE, () => this.scheduleRefresh()));
            }
            this.refresh();
        }

        scheduleRefresh() {
            if (this.pendingRefresh) return;
            this.pendingRefresh = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => { this.pendingRefresh = 0; this.refresh(); return GLib.SOURCE_REMOVE; });
        }

        async refresh() {
            const gen = (this.gen = (this.gen ?? 0) + 1);
            // Three independent async reads; each section fills in as its reply
            // lands, and a reply from a superseded refresh is dropped.
            // A GIO rejection is a GLib.Error, not a JS Error — never sort replies with
            // instanceof; carry the outcome explicitly.
            const attempt = (p) => p.then((v) => ({ ok: true, v }), (e) => ({ ok: false, message: e?.message ?? String(e) }));
            const [ws, wins, out] = await Promise.all([attempt(readWorkspaces()), attempt(readWindows()), attempt(readOutputs())]);
            if (gen !== this.gen || this.torn) return;
            for (let c = this.content.get_first_child(); c; c = this.content.get_first_child()) this.content.remove(c);
            const section = (title) => { const l = new Gtk.Label({ label: title, xalign: 0, css_classes: ['monitor-section'], margin_start: 12 }); this.content.append(l); };
            if (!ws.ok) section(`Workspaces: ${ws.message}`);
            else section(`Workspaces — ${ws.v.WorkspaceCount} total, active #${ws.v.ActiveWorkspace}, policy ${ws.v.Policy}, layouts ${ws.v.Layouts}`);
            if (!wins.ok || !Array.isArray(wins.v)) section(`Windows: ${wins.ok ? 'unexpected reply' : wins.message}`);
            else {
                const list = wins.v;
                section(`Windows — ${list.length}`);
                this.content.append(table(['id', 'app', 'title', 'ws', 'output', 'geometry', 'states', 'pid'],
                    list.map((w) => [w.id, w.app_id, w.title, w.workspace, w.output || '(primary)', Array.isArray(w.geometry) ? `${w.geometry[2]}×${w.geometry[3]} @ ${w.geometry[0]},${w.geometry[1]}` : '', (w.states ?? []).join(' ') + (w.focused ? ' ★' : ''), w.pid])));
            }
            if (!out.ok) section(`Outputs: ${out.message}`);
            else {
                section(`Outputs — backend ${out.v.backend ?? '?'}`);
                this.content.append(table(['name', 'make/model', 'logical', 'position', 'rotation', 'scale', 'primary'],
                    (out.v.outputs ?? []).map((o) => [o.name, `${o.make ?? ''} ${o.model ?? ''}`.trim(), `${o.width}×${o.height}`, `${o.x},${o.y}`, o.orientation, o.scale, o.primary ? 'yes' : ''])));
            }
            this.stamp.set_label(`updated ${new Date().toLocaleTimeString()}`);
        }

        teardown() {
            this.torn = true;
            for (const id of this.subs) Gio.DBus.session.signal_unsubscribe(id);
            this.subs = [];
            if (this.pendingRefresh) { GLib.source_remove(this.pendingRefresh); this.pendingRefresh = 0; }
        }
    });
