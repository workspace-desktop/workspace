// What the Media widget's tests share: a bar with the widget on it, fake players, and a
// web server with a cover.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import GdkPixbuf from 'gi://GdkPixbuf?version=2.0';
import Soup from 'gi://Soup?version=3.0';
import system from 'system';
import * as media from '../extensions/media@workspace/extension.js';
import { INSERT_CSS } from '../insert.js';
import { TRAY_CSS } from '../tray.js';

Gtk.init();

// The bar's own style sheet, as bar.js loads it: text heights and paddings count here.
{
    const [, bytes] = Gio.File.new_for_uri(import.meta.url).get_parent().get_parent().get_child('bar.js').load_contents(null);
    const src = new TextDecoder().decode(bytes);
    const call = 'css.load_from_string(';
    const at = src.indexOf(call, src.indexOf('function installHandleCss')) + call.length;
    const css = new Function('INSERT_CSS', 'TRAY_CSS', `return (${src.slice(at, src.indexOf('\n    );', at))});`)(INSERT_CSS, TRAY_CSS);
    const colors = ['accent #3584e4', 'accent_fg #ffffff', 'surface_bg #222226', 'panel_bg #333333', 'panel_fg #ffffff', 'surface_tint #222222',
        'panel_tint #333333'].map((c) => `@define-color workspace_${c};`).join('');
    const provider = new Gtk.CssProvider();
    provider.load_from_string(colors + css);
    Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
}

export const check = (cond, msg) => {
    if (!cond) {
        printerr(`FAIL ${msg}`);
        system.exit(1);
    }
    print(`ok ${msg}`);
};

export const spin = (ms) => {
    const end = Date.now() + ms;
    while (Date.now() < end) GLib.MainContext.default().iteration(false);
};

export const until = (cond, ms = 3000) => {
    const end = Date.now() + ms;
    while (!cond() && Date.now() < end) GLib.MainContext.default().iteration(false);
    return cond();
};

const walk = (root, fn) => {
    if (!root) return;
    fn(root);
    for (let c = root.get_first_child?.(); c; c = c.get_next_sibling?.()) walk(c, fn);
};

export const findAll = (root, pred) => {
    const out = [];
    walk(root, (w) => { if (pred(w)) out.push(w); });
    return out;
};

const xml = `<node>
<interface name="org.mpris.MediaPlayer2">
  <method name="Raise"/>
  <property name="Identity" type="s" access="read"/>
  <property name="DesktopEntry" type="s" access="read"/>
  <property name="CanRaise" type="b" access="read"/>
</interface>
<interface name="org.mpris.MediaPlayer2.Player">
  <method name="Play"/><method name="Pause"/><method name="Next"/><method name="Previous"/>
  <method name="SetPosition"><arg type="o" direction="in"/><arg type="x" direction="in"/></method>
  <signal name="Seeked"><arg type="x"/></signal>
  <property name="PlaybackStatus" type="s" access="read"/>
  <property name="Metadata" type="a{sv}" access="read"/>
  <property name="Position" type="x" access="read"/>
  <property name="Rate" type="d" access="read"/>
  <property name="CanControl" type="b" access="read"/>
  <property name="CanPlay" type="b" access="read"/>
  <property name="CanPause" type="b" access="read"/>
  <property name="CanSeek" type="b" access="read"/>
  <property name="CanGoNext" type="b" access="read"/>
  <property name="CanGoPrevious" type="b" access="read"/>
</interface></node>`;
const node = Gio.DBusNodeInfo.new_for_xml(xml);
export const ROOT_IFACE = 'org.mpris.MediaPlayer2';
export const PLAYER_IFACE = 'org.mpris.MediaPlayer2.Player';

export function makeFakePlayer(props) {
    const conn = Gio.DBusConnection.new_for_address_sync(
        GLib.getenv('DBUS_SESSION_BUS_ADDRESS'),
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        null, null
    );
    const calls = [];
    for (const iface of node.interfaces) {
        conn.register_object(
            '/org/mpris/MediaPlayer2',
            iface,
            (_c, _s, _p, ifaceName, method, params, inv) => {
                calls.push({ iface: ifaceName, method, args: params.deepUnpack() });
                inv.return_value(null);
            },
            (_c, _s, _p, ifaceName, prop) => props[ifaceName]?.[prop] ?? null,
            null
        );
    }
    const dbus = (m, sig, args) => conn.call_sync(
        'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
        m, new GLib.Variant(sig, args), null, 0, -1, null
    );
    return {
        conn,
        calls,
        props,
        own: (n) => dbus('RequestName', '(su)', [n, 4]),
        release: (n) => dbus('ReleaseName', '(s)', [n]),
        changed: (changed) => conn.emit_signal(
            null, '/org/mpris/MediaPlayer2', 'org.freedesktop.DBus.Properties',
            'PropertiesChanged', new GLib.Variant('(sa{sv}as)', [PLAYER_IFACE, changed, []])
        ),
        seeked: (us) => conn.emit_signal(
            null, '/org/mpris/MediaPlayer2', PLAYER_IFACE, 'Seeked', new GLib.Variant('(x)', [us])
        ),
    };
}

// A player with every control. `art` is its cover's address.
export const songPlayer = ({ identity, title, artist = 'Band', status = 'Playing', art = '', id = '/org/example/1' }) => {
    const V = (type, value) => new GLib.Variant(type, value);
    const yes = Object.fromEntries(['CanControl', 'CanPlay', 'CanPause', 'CanGoNext', 'CanGoPrevious']
        .map((name) => [name, V('b', true)]));
    return makeFakePlayer({
        [ROOT_IFACE]: { Identity: V('s', identity), DesktopEntry: V('s', `org.workspace.test.${identity}`), CanRaise: V('b', false) },
        [PLAYER_IFACE]: {
            ...yes, CanSeek: V('b', false), Position: V('x', 1e6), Rate: V('d', 1), PlaybackStatus: V('s', status),
            Metadata: V('a{sv}', {
                'mpris:trackid': V('o', id), 'xesam:title': V('s', title), 'xesam:artist': V('as', [artist]),
                'mpris:length': V('x', 90e6), ...(art && { 'mpris:artUrl': V('s', art) }),
            }),
        },
    });
};

export const tmpDir = GLib.dir_make_tmp('media-ui-test-XXXXXX');
const artPath = `${tmpDir}/cover.png`;
const pb = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, 96, 96);
pb.fill(0xe8703aff);
pb.savev(artPath, 'png', [], []);
const [, artPngBytes] = GLib.file_get_contents(artPath);
export const artUrl = Gio.File.new_for_path(artPath).get_uri();

// Local HTTP server to confirm sandboxCheck('/proc') allows http(s) album art
// for an unsandboxed host player (regression test for missing procDir).
export const http = { hits: 0 };
export const httpServer = new Soup.Server({});
httpServer.add_handler('/http-cover.png', (_s, msg) => {
    http.hits += 1;
    msg.set_status(200, null);
    msg.get_response_headers().set_content_type('image/png', null);
    msg.get_response_body().append_bytes(new GLib.Bytes(artPngBytes));
});
httpServer.listen_local(0, Soup.ServerListenOptions.IPV4_ONLY);
export const httpPort = httpServer.get_uris()[0].get_port();
export const httpArtUrl = `http://127.0.0.1:${httpPort}/http-cover.png`;

const bus = Gio.DBus.session;
let haveStats = true;
// The match rules of this connection, 0 on a bus without the Stats interface.
export const matchRules = () => {
    if (!haveStats) return 0;
    try {
        return bus.call_sync(
            'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus.Debug.Stats',
            'GetConnectionStats', new GLib.Variant('(s)', [bus.get_unique_name()]), null, 0, -1, null
        ).deep_unpack()[0].MatchRules.deep_unpack();
    } catch (e) {
        haveStats = false;
        return 0;
    }
};

// One bar with a Media widget, as the bar's extension host runs it.
export function makeBar({ size = 36, edge = 'top' } = {}) {
    const h = { size, edge, timers: new Set(), cleanups: [], handlers: [], listeners: [] };
    h.ctx = {
        Gtk,
        Gdk,
        GLib,
        Gio,
        dataDir: tmpDir,
        get barSize() { return h.size; },
        get barEdge() { return h.edge; },
        onBarChanged: (cb) => h.listeners.push(cb),
        connect: (obj, sig, cb) => {
            const id = obj.connect(sig, cb);
            h.handlers.push({ obj, id });
            return id;
        },
        onCleanup: (fn) => h.cleanups.push(fn),
        logError: (e, m) => printerr(`${m}: ${e}`),
        timeoutAdd: (ms, cb) => {
            let id = 0;
            id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, (...a) => {
                const keep = cb(...a);
                if (!keep) h.timers.delete(id);
                return keep;
            });
            h.timers.add(id);
            return id;
        },
        timeoutRemove: (id) => {
            if (id && h.timers.delete(id)) GLib.source_remove(id);
        },
    };
    const box = new Gtk.Box();
    box.add_css_class('bar-surface');
    h.reshape = (newSize, newEdge = h.edge) => {
        h.size = newSize;
        h.edge = newEdge;
        const v = h.edge === 'left' || h.edge === 'right';
        const thick = h.size > 0 ? h.size : 32;
        box.set_orientation(v ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL);
        box.remove_css_class(v ? 'bar-surface-h' : 'bar-surface-v');
        box.add_css_class(v ? 'bar-surface-v' : 'bar-surface-h');
        box.set_size_request(v ? thick : -1, v ? -1 : thick);
        for (const cb of h.listeners) cb({ edge: h.edge, size: h.size });
    };
    // How thick the bar gets with the widget on it.
    h.thickness = () => box.measure(box.get_orientation() === Gtk.Orientation.VERTICAL
        ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL, -1)[1];
    h.win = new Gtk.Window({ child: box, default_width: 500, decorated: false });
    h.ext = media.enable(h.ctx);
    box.append(h.ext.widget);
    h.reshape(size, edge);
    h.win.present();
    h.part = (cls) => findAll(h.ext.widget, (w) => w.has_css_class?.(cls))[0];
    h.end = () => {
        for (const { obj, id } of h.handlers) {
            try { obj.disconnect(id); } catch (e) { /* already disconnected */ }
        }
        for (const fn of h.cleanups) fn();
        h.win.destroy();
    };
    return h;
}
