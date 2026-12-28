// GTK4 integration test for the bar Media extension: cover art, stacked title
// and artist, bar-size/edge adaptation, click popover controls, player pinning,
// and timer / match-rule cleanup.
// Run: python3 desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/media-ui.test.gjs

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import GdkPixbuf from 'gi://GdkPixbuf?version=2.0';
import Soup from 'gi://Soup?version=3.0';
import system from 'system';
import * as media from '../extensions/media@workspace/extension.js';

Gtk.init();

const check = (cond, msg) => {
    if (!cond) {
        printerr(`FAIL ${msg}`);
        system.exit(1);
    }
    print(`ok ${msg}`);
};

const spin = (ms) => {
    const end = Date.now() + ms;
    while (Date.now() < end) GLib.MainContext.default().iteration(false);
};

const until = (cond, ms = 3000) => {
    const end = Date.now() + ms;
    while (!cond() && Date.now() < end) GLib.MainContext.default().iteration(false);
    return cond();
};

const walk = (root, fn) => {
    if (!root) return;
    fn(root);
    for (let c = root.get_first_child?.(); c; c = c.get_next_sibling?.()) walk(c, fn);
};

const findAll = (root, pred) => {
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
const ROOT_IFACE = 'org.mpris.MediaPlayer2';
const PLAYER_IFACE = 'org.mpris.MediaPlayer2.Player';

function makeFakePlayer(props) {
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

const tmpDir = GLib.dir_make_tmp('media-ui-test-XXXXXX');
const artPath = `${tmpDir}/cover.png`;
const pb = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, 96, 96);
pb.fill(0xe8703aff);
pb.savev(artPath, 'png', [], []);
const [, artPngBytes] = GLib.file_get_contents(artPath);
const artUrl = Gio.File.new_for_path(artPath).get_uri();

// Local HTTP server to confirm sandboxCheck('/proc') allows http(s) album art
// for an unsandboxed host player (regression test for missing procDir).
let httpHits = 0;
const httpServer = new Soup.Server({});
httpServer.add_handler('/http-cover.png', (_s, msg) => {
    httpHits += 1;
    msg.set_status(200, null);
    msg.get_response_headers().set_content_type('image/png', null);
    msg.get_response_body().append_bytes(new GLib.Bytes(artPngBytes));
});
httpServer.listen_local(0, Soup.ServerListenOptions.IPV4_ONLY);
const httpPort = httpServer.get_uris()[0].get_port();
const httpArtUrl = `http://127.0.0.1:${httpPort}/http-cover.png`;

const bus = Gio.DBus.session;
let haveStats = true;
const matchRules = () => {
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

const baseRules = matchRules();

const activeTimers = new Set();
const cleanups = [];
const handlers = [];
const barListeners = [];
let curBarSize = 36;
let curBarEdge = 'top';

const ctx = {
    Gtk,
    Gdk,
    GLib,
    Gio,
    dataDir: tmpDir,
    get barSize() { return curBarSize; },
    get barEdge() { return curBarEdge; },
    onBarChanged: (cb) => barListeners.push(cb),
    connect: (obj, sig, cb) => {
        const id = obj.connect(sig, cb);
        handlers.push({ obj, id });
        return id;
    },
    onCleanup: (fn) => cleanups.push(fn),
    logError: (e, m) => printerr(`${m}: ${e}`),
    timeoutAdd: (ms, cb) => {
        let id = 0;
        id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, (...a) => {
            const keep = cb(...a);
            if (!keep) activeTimers.delete(id);
            return keep;
        });
        activeTimers.add(id);
        return id;
    },
    timeoutRemove: (id) => {
        if (id && activeTimers.delete(id)) GLib.source_remove(id);
    },
};

const p1 = makeFakePlayer({
    [ROOT_IFACE]: {
        Identity: new GLib.Variant('s', 'Spotify'),
        DesktopEntry: new GLib.Variant('s', 'spotify'),
        CanRaise: new GLib.Variant('b', true),
    },
    [PLAYER_IFACE]: {
        PlaybackStatus: new GLib.Variant('s', 'Playing'),
        Metadata: new GLib.Variant('a{sv}', {
            'mpris:trackid': new GLib.Variant('o', '/org/example/track/1'),
            'xesam:title': new GLib.Variant('s', 'Out of Control'),
            'xesam:artist': new GLib.Variant('as', ['Zorro', 'Lupus Nocte']),
            'mpris:length': new GLib.Variant('x', 214_000_000),
            'mpris:artUrl': new GLib.Variant('s', artUrl),
        }),
        Position: new GLib.Variant('x', 42_000_000),
        Rate: new GLib.Variant('d', 1.0),
        CanControl: new GLib.Variant('b', true),
        CanPlay: new GLib.Variant('b', true),
        CanPause: new GLib.Variant('b', true),
        CanSeek: new GLib.Variant('b', true),
        CanGoNext: new GLib.Variant('b', true),
        CanGoPrevious: new GLib.Variant('b', true),
    },
});
p1.own('org.mpris.MediaPlayer2.spotify');
spin(150);

const win = new Gtk.Window({ default_width: 500, default_height: 80 });
const barBox = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL });
barBox.add_css_class('bar-surface');
win.set_child(barBox);

const ext = media.enable(ctx);
barBox.append(ext.widget);
win.present();

const titleLabel = findAll(ext.widget, (w) => w.has_css_class?.('media-bar-title'))[0];
const artistLabel = findAll(ext.widget, (w) => w.has_css_class?.('media-bar-artist'))[0];
const artFrame = findAll(ext.widget, (w) => w.has_css_class?.('media-bar-art'))[0];
const artImg = artFrame?.get_first_child();
const pillBtn = findAll(ext.widget, (w) => w.has_css_class?.('media-bar-btn'))[0];
const waveArea = findAll(ext.widget, (w) => w.has_css_class?.('media-bar-wave'))[0];
const textBox = findAll(ext.widget, (w) => w.has_css_class?.('media-bar-text'))[0];

check(until(() => ext.widget.get_visible() && titleLabel.get_label() === 'Out of Control'),
    'bar shows title for active player');
check(artistLabel.get_visible() && artistLabel.get_label() === 'Zorro, Lupus Nocte',
    'bar shows stacked artist line on 36 px bar');
check(until(() => artImg.get_storage_type() === Gtk.ImageType.PAINTABLE),
    'bar loads album art paintable');
check(!artFrame.has_css_class('fallback'), 'fallback class cleared when cover art loads');
check(Boolean(waveArea), 'waveform drawing area mounted');
check(pillBtn.has_css_class('media-bar-default'), '36 px bar applies default size class');

// Switching track to an HTTP cover URL loads via sandboxCheck('/proc') + artLoader.
const prevPaintable = artImg.get_paintable();
p1.props[PLAYER_IFACE].Metadata = new GLib.Variant('a{sv}', {
    'mpris:trackid': new GLib.Variant('o', '/org/example/track/1b'),
    'xesam:title': new GLib.Variant('s', 'HTTP Art Track'),
    'xesam:artist': new GLib.Variant('as', ['Zorro']),
    'mpris:length': new GLib.Variant('x', 200_000_000),
    'mpris:artUrl': new GLib.Variant('s', httpArtUrl),
});
p1.changed({ Metadata: p1.props[PLAYER_IFACE].Metadata });
check(until(() => titleLabel.get_label() === 'HTTP Art Track' && httpHits >= 1
    && artImg.get_storage_type() === Gtk.ImageType.PAINTABLE
    && artImg.get_paintable() !== prevPaintable, 5000),
    'host player loads http album art through sandboxCheck(/proc)');

// Restore original title for remaining checks.
p1.props[PLAYER_IFACE].Metadata = new GLib.Variant('a{sv}', {
    'mpris:trackid': new GLib.Variant('o', '/org/example/track/1'),
    'xesam:title': new GLib.Variant('s', 'Out of Control'),
    'xesam:artist': new GLib.Variant('as', ['Zorro', 'Lupus Nocte']),
    'mpris:length': new GLib.Variant('x', 214_000_000),
    'mpris:artUrl': new GLib.Variant('s', artUrl),
});
p1.changed({ Metadata: p1.props[PLAYER_IFACE].Metadata });
check(until(() => titleLabel.get_label() === 'Out of Control'), 'restored file-art track title');

// Tall bar (56 px, trailer proportions) updates class and keeps stacked text.
curBarSize = 56;
for (const cb of barListeners) cb({ edge: curBarEdge, size: curBarSize });
spin(80);
check(pillBtn.has_css_class('media-bar-tall'), '56 px bar switches to tall size class');
check(artistLabel.get_visible(), '56 px bar keeps two-line stacked labels');

// Compact bar (28 px) collapses to a single line.
curBarSize = 28;
for (const cb of barListeners) cb({ edge: curBarEdge, size: curBarSize });
spin(80);
check(pillBtn.has_css_class('media-bar-compact'), '28 px bar switches to compact size class');
check(!artistLabel.get_visible(), '28 px bar hides second line');
check(titleLabel.get_label() === 'Out of Control · Zorro, Lupus Nocte', 'compact bar joins title and artist');

// Vertical bar hides text box and keeps art + waveform.
curBarSize = 40;
curBarEdge = 'left';
for (const cb of barListeners) cb({ edge: curBarEdge, size: curBarSize });
spin(80);
check(pillBtn.has_css_class('media-bar-vertical'), 'left bar applies vertical class');
check(!textBox.get_visible(), 'vertical bar hides text block');

// Restore default top 36 px bar.
curBarSize = 36;
curBarEdge = 'top';
for (const cb of barListeners) cb({ edge: curBarEdge, size: curBarSize });
spin(80);
check(textBox.get_visible() && artistLabel.get_visible(), 'restored top bar shows stacked text again');

// Opening the popover shows the media card with transport controls and seek bar.
const rulesBeforePop = matchRules();
pillBtn.emit('clicked');
spin(200);
const popover = findAll(pillBtn, (w) => w instanceof Gtk.Popover && w.has_css_class('media-bar-popover'))[0];
check(Boolean(popover) && popover.get_visible(), 'clicking pill opens media popover');
check(popover.has_css_class('workspace-menu') && popover.has_css_class('quick-settings'),
    'popover carries workspace-menu and quick-settings classes for theme glass styling');
const playBtn = findAll(popover, (w) => w.has_css_class?.('qs-media-play'))[0];
const nextBtn = findAll(popover, (w) => w.has_css_class?.('qs-media-ctl') && w.get_tooltip_text?.() === 'Next track')[0];
const seekScale = findAll(popover, (w) => w.has_css_class?.('qs-media-seek'))[0];
check(Boolean(playBtn) && Boolean(nextBtn) && Boolean(seekScale), 'popover builds media card controls and seek bar');
check(until(() => seekScale.get_parent().get_visible()), 'seek bar becomes visible once Position arrives');

playBtn.emit('clicked');
nextBtn.emit('clicked');
check(until(() => p1.calls.some((c) => c.method === 'Pause') && p1.calls.some((c) => c.method === 'Next')),
    'popover transport buttons invoke MPRIS Pause and Next');

// Closing popover drops Seeked subscription and stops popover timers.
popover.popdown();
spin(150);
check(!popover.get_visible(), 'popover closes cleanly');
if (haveStats) check(matchRules() <= rulesBeforePop, `popover close drops Seeked rule (${matchRules()} vs ${rulesBeforePop})`);

// Second player + pinning switches displayed player and persists to disk.
const p2 = makeFakePlayer({
    [ROOT_IFACE]: {
        Identity: new GLib.Variant('s', 'Amberol'),
        DesktopEntry: new GLib.Variant('s', 'io.bassi.Amberol'),
        CanRaise: new GLib.Variant('b', true),
    },
    [PLAYER_IFACE]: {
        PlaybackStatus: new GLib.Variant('s', 'Paused'),
        Metadata: new GLib.Variant('a{sv}', {
            'mpris:trackid': new GLib.Variant('o', '/org/example/track/2'),
            'xesam:title': new GLib.Variant('s', 'Midnight Run'),
            'xesam:artist': new GLib.Variant('as', ['Signal']),
            'mpris:length': new GLib.Variant('x', 180_000_000),
        }),
        Position: new GLib.Variant('x', 10_000_000),
        Rate: new GLib.Variant('d', 1.0),
        CanControl: new GLib.Variant('b', true),
        CanPlay: new GLib.Variant('b', true),
        CanPause: new GLib.Variant('b', true),
        CanSeek: new GLib.Variant('b', false),
        CanGoNext: new GLib.Variant('b', true),
        CanGoPrevious: new GLib.Variant('b', true),
    },
});
p2.own('org.mpris.MediaPlayer2.amberol');
spin(250);
// Playing p1 still wins before pinning.
check(titleLabel.get_label() === 'Out of Control', 'playing player stays active ahead of paused player');

const menu = ext.contextMenu();
const pinAmberol = menu.find((e) => e.label === 'Pin Amberol');
check(Boolean(pinAmberol), 'context menu lists Pin Amberol');

// Context menu omits Pause/Play when player reports CanPause=false / CanPlay=false.
p1.props[PLAYER_IFACE].CanPause = new GLib.Variant('b', false);
p1.changed({ CanPause: p1.props[PLAYER_IFACE].CanPause });
spin(200);
check(!ext.contextMenu().some((e) => e.label === 'Pause'), 'context menu omits Pause when CanPause=false');
p1.props[PLAYER_IFACE].CanPause = new GLib.Variant('b', true);
p1.props[PLAYER_IFACE].PlaybackStatus = new GLib.Variant('s', 'Paused');
p1.props[PLAYER_IFACE].CanPlay = new GLib.Variant('b', false);
p1.changed({
    CanPause: p1.props[PLAYER_IFACE].CanPause,
    PlaybackStatus: p1.props[PLAYER_IFACE].PlaybackStatus,
    CanPlay: p1.props[PLAYER_IFACE].CanPlay,
});
spin(200);
check(!ext.contextMenu().some((e) => e.label === 'Play'), 'context menu omits Play when CanPlay=false');
p1.props[PLAYER_IFACE].PlaybackStatus = new GLib.Variant('s', 'Playing');
p1.props[PLAYER_IFACE].CanPlay = new GLib.Variant('b', true);
p1.changed({
    PlaybackStatus: p1.props[PLAYER_IFACE].PlaybackStatus,
    CanPlay: p1.props[PLAYER_IFACE].CanPlay,
});
spin(200);
check(ext.contextMenu().some((e) => e.label === 'Pause'), 'context menu restores Pause when CanPause=true');

pinAmberol.activate();
spin(100);
check(titleLabel.get_label() === 'Midnight Run', 'pinning switches bar to pinned player');
const [okPin, pinBytes] = GLib.file_get_contents(`${tmpDir}/pinned-player`);
check(okPin && new TextDecoder().decode(pinBytes).trim() === 'amberol', 'pinned player persisted to dataDir');

// Paused active player keeps zero timers when popover is closed.
spin(100);
check(activeTimers.size === 0, `paused player with closed popover keeps zero timers (${activeTimers.size})`);

// Unpin Amberol, release both real players, and publish an empty stopped browser
// player (CanPlay=false, empty metadata). Bar must stay hidden instead of showing
// a dead button whose popover cannot open.
const unpinAmberol = ext.contextMenu().find((e) => e.label === 'Unpin Amberol');
check(Boolean(unpinAmberol), 'context menu lists Unpin Amberol');
unpinAmberol.activate();
p1.release('org.mpris.MediaPlayer2.spotify');
p2.release('org.mpris.MediaPlayer2.amberol');
check(until(() => !ext.widget.get_visible()), 'bar hides after real players leave');

const pEmpty = makeFakePlayer({
    [ROOT_IFACE]: {
        Identity: new GLib.Variant('s', 'EmptyBrowser'),
        DesktopEntry: new GLib.Variant('s', 'chromium'),
        CanRaise: new GLib.Variant('b', false),
    },
    [PLAYER_IFACE]: {
        PlaybackStatus: new GLib.Variant('s', 'Stopped'),
        Metadata: new GLib.Variant('a{sv}', {}),
        Position: new GLib.Variant('x', 0),
        Rate: new GLib.Variant('d', 1.0),
        CanControl: new GLib.Variant('b', true),
        CanPlay: new GLib.Variant('b', false),
        CanPause: new GLib.Variant('b', false),
        CanSeek: new GLib.Variant('b', false),
        CanGoNext: new GLib.Variant('b', false),
        CanGoPrevious: new GLib.Variant('b', false),
    },
});
pEmpty.own('org.mpris.MediaPlayer2.emptybrowser');
spin(250);
check(!ext.widget.get_visible(), 'stopped player with no metadata and CanPlay=false stays hidden from bar');
pEmpty.release('org.mpris.MediaPlayer2.emptybrowser');
spin(100);

// Teardown leaves zero timers and drops every D-Bus match rule.
for (const { obj, id } of handlers) {
    try { obj.disconnect(id); } catch (e) { /* already disconnected */ }
}
for (const fn of cleanups) fn();
httpServer.disconnect();
win.destroy();
spin(200);
check(activeTimers.size === 0, `cleanup leaves zero timers (${activeTimers.size})`);
if (haveStats) check(matchRules() <= baseRules, `cleanup drops every match rule (${matchRules()} vs ${baseRules})`);
print('media-ui: all checks passed');
system.exit(0);
