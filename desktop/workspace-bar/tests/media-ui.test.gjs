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
import { snapshotEntries } from '../menuentry.js';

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

// Two instances sharing the same normalized bus id (chromium) must select and
// highlight the exact same instance in both bar pill and popover cards.
const makeChromeInstance = (status, title, trackId) => makeFakePlayer({
    [ROOT_IFACE]: {
        Identity: new GLib.Variant('s', 'Chromium'),
        DesktopEntry: new GLib.Variant('s', 'org.workspace.test.FakeBrowser'),
        CanRaise: new GLib.Variant('b', true),
    },
    [PLAYER_IFACE]: {
        PlaybackStatus: new GLib.Variant('s', status),
        Metadata: new GLib.Variant('a{sv}', {
            'mpris:trackid': new GLib.Variant('o', trackId),
            'xesam:title': new GLib.Variant('s', title),
            'xesam:artist': new GLib.Variant('as', ['Browser']),
            'mpris:length': new GLib.Variant('x', 120_000_000),
        }),
        Position: new GLib.Variant('x', 5_000_000),
        Rate: new GLib.Variant('d', 1.0),
        CanControl: new GLib.Variant('b', true),
        CanPlay: new GLib.Variant('b', true),
        CanPause: new GLib.Variant('b', true),
        CanSeek: new GLib.Variant('b', false),
        CanGoNext: new GLib.Variant('b', true),
        CanGoPrevious: new GLib.Variant('b', true),
    },
});
const pChrome1 = makeChromeInstance('Paused', 'Paused Tab', '/org/example/chrome/1');
const pChrome2 = makeChromeInstance('Playing', 'Playing Tab', '/org/example/chrome/2');
pChrome1.own('org.mpris.MediaPlayer2.chromium.instance101');
spin(150);
pChrome2.own('org.mpris.MediaPlayer2.chromium.instance202');
check(until(() => ext.widget.get_visible() && titleLabel.get_label() === 'Playing Tab'),
    'playing chromium instance leads before pinning');

pillBtn.emit('clicked');
spin(200);
const cardInfo = () => findAll(popover, (w) => w.has_css_class?.('qs-media-card') && w.get_visible())
    .map((card) => {
        const t = findAll(card, (w) => w.has_css_class?.('qs-media-title'))[0];
        return {
            title: t?.get_text?.() ?? t?.get_label?.() ?? '',
            pinBtn: findAll(card, (w) => w.has_css_class?.('qs-media-pin'))[0],
        };
    });

check(until(() => cardInfo().length === 2), 'popover shows both chromium instances');
let cards = cardInfo();
check(cards[0].title === 'Playing Tab' && cards[1].title === 'Paused Tab',
    'popover orders playing chromium instance ahead of paused instance');

cards[1].pinBtn.emit('clicked');
spin(100);
cards = cardInfo();
check(titleLabel.get_label() === 'Paused Tab' && cards[0].title === 'Paused Tab',
    'pinning paused chromium instance aligns bar and popover card order');
check(cards[0].pinBtn.has_css_class('pinned') && !cards[1].pinBtn.has_css_class('pinned'),
    'only the pinned paused chromium card shows the pinned state');

cards[1].pinBtn.emit('clicked');
spin(100);
cards = cardInfo();
check(titleLabel.get_label() === 'Playing Tab' && cards[0].title === 'Playing Tab',
    'pinning playing chromium instance switches both bar and popover to it');
check(cards[0].pinBtn.has_css_class('pinned') && !cards[1].pinBtn.has_css_class('pinned'),
    'only the pinned playing chromium card shows the pinned state');

const chromeMenu = ext.contextMenu();
check(chromeMenu.some((e) => e.label === 'Unpin Chromium · Playing Tab')
    && chromeMenu.some((e) => e.label === 'Pin Chromium · Paused Tab'),
    'context menu disambiguates same-app instances by track title');
chromeMenu.find((e) => e.label === 'Pin Chromium · Paused Tab').activate();
spin(100);
cards = cardInfo();
check(titleLabel.get_label() === 'Paused Tab' && cards[0].title === 'Paused Tab',
    'context menu pin aligns bar and popover on paused chromium instance');

pChrome1.release('org.mpris.MediaPlayer2.chromium.instance101');
check(until(() => titleLabel.get_label() === 'Playing Tab' && cardInfo().length === 1 && cardInfo()[0].title === 'Playing Tab'),
    'removing pinned chromium instance falls back to sibling chromium instance');

const unpinChrome = ext.contextMenu().find((e) => e.label === 'Unpin Chromium');
check(Boolean(unpinChrome), 'single remaining chromium instance uses unpin label without suffix');
unpinChrome.activate();
spin(100);
const [okChromePin, chromePinBytes] = GLib.file_get_contents(`${tmpDir}/pinned-player`);
check(okChromePin && new TextDecoder().decode(chromePinBytes).trim() === '',
    'unpinning clears persisted pinned-player file');
popover.popdown();
spin(100);
pChrome2.release('org.mpris.MediaPlayer2.chromium.instance202');
check(until(() => !ext.widget.get_visible()), 'bar hides after chromium instances leave');

// Context menu entries carry stable ids matching inbar.js freshEntry checks so
// a player exiting or reordering while the menu sits open cannot retarget a click.
const makeMenuPlayer = (identity, desktopEntry, title, trackId) => makeFakePlayer({
    [ROOT_IFACE]: {
        Identity: new GLib.Variant('s', identity),
        DesktopEntry: new GLib.Variant('s', desktopEntry),
        CanRaise: new GLib.Variant('b', true),
    },
    [PLAYER_IFACE]: {
        PlaybackStatus: new GLib.Variant('s', 'Playing'),
        Metadata: new GLib.Variant('a{sv}', {
            'mpris:trackid': new GLib.Variant('o', trackId),
            'xesam:title': new GLib.Variant('s', title),
            'xesam:artist': new GLib.Variant('as', ['Menu']),
            'mpris:length': new GLib.Variant('x', 90_000_000),
        }),
        Position: new GLib.Variant('x', 1_000_000),
        Rate: new GLib.Variant('d', 1.0),
        CanControl: new GLib.Variant('b', true),
        CanPlay: new GLib.Variant('b', true),
        CanPause: new GLib.Variant('b', true),
        CanSeek: new GLib.Variant('b', false),
        CanGoNext: new GLib.Variant('b', true),
        CanGoPrevious: new GLib.Variant('b', true),
    },
});
const pMenuA = makeMenuPlayer('Menu A', 'org.workspace.test.FakeMenuA', 'Track A', '/org/example/menu/a');
const pMenuB = makeMenuPlayer('Menu B', 'org.workspace.test.FakeMenuB', 'Track B', '/org/example/menu/b');
pMenuA.own('org.mpris.MediaPlayer2.menua');
check(until(() => ext.widget.get_visible() && titleLabel.get_label() === 'Track A'),
    'first playing menu test player leads');
pMenuB.own('org.mpris.MediaPlayer2.menub');
spin(150);
const menuOpened = snapshotEntries(ext.contextMenu());
check(menuOpened[0]?.label === 'Pause' && menuOpened[0]?.id?.startsWith('pause:org.mpris.MediaPlayer2.menua:'),
    'context menu pause entry carries active player bus and seq id');
pMenuA.release('org.mpris.MediaPlayer2.menua');
check(until(() => titleLabel.get_label() === 'Track B'),
    'second menu test player takes over after first exits');
const menuAfterExit = snapshotEntries(ext.contextMenu());
check(menuAfterExit[0]?.label === 'Pause' && menuAfterExit[0]?.id !== menuOpened[0]?.id
    && menuAfterExit[0]?.id?.startsWith('pause:org.mpris.MediaPlayer2.menub:'),
    'pause entry id changes when active player exits while menu is open');
pMenuB.release('org.mpris.MediaPlayer2.menub');
check(until(() => !ext.widget.get_visible()), 'bar hides after menu exit test players leave');

const longSharedTitle = 'Shared Track Title That Exceeds Thirty Two Characters Easily';
const pDup1 = makeChromeInstance('Paused', longSharedTitle, '/org/example/dup/1');
const pDup2 = makeChromeInstance('Playing', longSharedTitle, '/org/example/dup/2');
pDup1.own('org.mpris.MediaPlayer2.chromium.instance301');
spin(150);
pDup2.own('org.mpris.MediaPlayer2.chromium.instance302');
check(until(() => {
    const entries = snapshotEntries(ext.contextMenu());
    return ext.widget.get_visible()
        && titleLabel.get_label() === longSharedTitle
        && entries[0]?.id?.startsWith('pause:org.mpris.MediaPlayer2.chromium.instance302:')
        && entries.filter((e) => e.id?.startsWith('pin:')).length === 2;
}), 'playing duplicate-title chromium instance leads');
const dupOpened = snapshotEntries(ext.contextMenu());
const dupPinIdx = dupOpened.findIndex((e) => e.id?.startsWith('pin:'));
const dupPinEntries = dupOpened.filter((e) => e.id?.startsWith('pin:'));
check(dupPinIdx >= 0 && dupPinEntries.length === 2
    && dupPinEntries[0].id !== dupPinEntries[1].id
    && dupPinEntries[0].id.startsWith('pin:org.mpris.MediaPlayer2.chromium.instance302:')
    && dupPinEntries[1].id.startsWith('pin:org.mpris.MediaPlayer2.chromium.instance301:'),
    'duplicate-title chromium pin entries carry distinct bus and seq ids');
const maxDupLabelLen = 'Pin Chromium · '.length + 32 + 4;
check(dupPinEntries.every((e) => e.label.length <= maxDupLabelLen && e.label.includes('…')),
    'disambiguated context menu labels cap long track titles');

pDup1.props[PLAYER_IFACE].PlaybackStatus = new GLib.Variant('s', 'Playing');
pDup2.props[PLAYER_IFACE].PlaybackStatus = new GLib.Variant('s', 'Paused');
pDup1.changed({ PlaybackStatus: pDup1.props[PLAYER_IFACE].PlaybackStatus });
pDup2.changed({ PlaybackStatus: pDup2.props[PLAYER_IFACE].PlaybackStatus });
until(() => snapshotEntries(ext.contextMenu())[0]?.id?.startsWith('pause:org.mpris.MediaPlayer2.chromium.instance301:'));
const dupSwapped = snapshotEntries(ext.contextMenu());
check(dupSwapped[dupPinIdx]?.label === dupOpened[dupPinIdx]?.label
    && dupSwapped[dupPinIdx]?.id !== dupOpened[dupPinIdx]?.id
    && dupSwapped[dupPinIdx]?.id?.startsWith('pin:org.mpris.MediaPlayer2.chromium.instance301:'),
    'reordered identical-title pin entry keeps label but changes id');

dupSwapped[dupPinIdx].activate();
spin(100);
const dupAfterPin = snapshotEntries(ext.contextMenu());
const pinnedDupEntry = dupAfterPin.find((e) => e.id?.startsWith('unpin:org.mpris.MediaPlayer2.chromium.instance301:'));
check(Boolean(pinnedDupEntry), 'pinning changes entry id prefix from pin to unpin');
pinnedDupEntry.activate();
spin(100);
const [okDupPin, dupPinBytes] = GLib.file_get_contents(`${tmpDir}/pinned-player`);
check(okDupPin && new TextDecoder().decode(dupPinBytes).trim() === '',
    'unpinning duplicate-title instance clears persisted pinned-player file');
pDup1.release('org.mpris.MediaPlayer2.chromium.instance301');
pDup2.release('org.mpris.MediaPlayer2.chromium.instance302');
check(until(() => !ext.widget.get_visible()), 'bar hides after duplicate-title instances leave');

// An initial empty GetAll dictionary must be retried so properties that appear
// without a PropertiesChanged signal become visible on the bar.
const propsXml = `<node>
<interface name="org.freedesktop.DBus.Properties">
  <method name="GetAll">
    <arg type="s" direction="in" name="interface_name"/>
    <arg type="a{sv}" direction="out" name="props"/>
  </method>
</interface></node>`;
const propsIface = Gio.DBusNodeInfo.new_for_xml(propsXml).interfaces[0];
const lateConn = Gio.DBusConnection.new_for_address_sync(
    GLib.getenv('DBUS_SESSION_BUS_ADDRESS'),
    Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
    null, null
);
let getAllCalls = 0;
lateConn.register_object(
    '/org/mpris/MediaPlayer2',
    propsIface,
    (_c, _s, _p, _i, method, params, inv) => {
        if (method !== 'GetAll') {
            inv.return_dbus_error('org.freedesktop.DBus.Error.UnknownMethod', method);
            return;
        }
        const [ifaceName] = params.deepUnpack();
        if (ifaceName === PLAYER_IFACE) {
            getAllCalls += 1;
            if (getAllCalls === 1) {
                inv.return_value(new GLib.Variant('(a{sv})', [{}]));
                return;
            }
            inv.return_value(new GLib.Variant('(a{sv})', [{
                PlaybackStatus: new GLib.Variant('s', 'Playing'),
                Metadata: new GLib.Variant('a{sv}', {
                    'mpris:trackid': new GLib.Variant('o', '/org/example/late/1'),
                    'xesam:title': new GLib.Variant('s', 'After Empty GetAll'),
                    'xesam:artist': new GLib.Variant('as', ['Late']),
                }),
                CanControl: new GLib.Variant('b', true),
                CanPlay: new GLib.Variant('b', true),
                CanPause: new GLib.Variant('b', true),
            }]));
            return;
        }
        inv.return_value(new GLib.Variant('(a{sv})', [{}]));
    },
    null,
    null
);
lateConn.call_sync(
    'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
    'RequestName', new GLib.Variant('(su)', ['org.mpris.MediaPlayer2.lateempty', 4]), null, 0, -1, null
);
check(until(() => getAllCalls >= 2 && ext.widget.get_visible() && titleLabel.get_label() === 'After Empty GetAll', 2500),
    `empty initial GetAll reply is retried (calls=${getAllCalls})`);
lateConn.call_sync(
    'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
    'ReleaseName', new GLib.Variant('(s)', ['org.mpris.MediaPlayer2.lateempty']), null, 0, -1, null
);
check(until(() => !ext.widget.get_visible()), 'bar hides after lateempty player leaves');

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
