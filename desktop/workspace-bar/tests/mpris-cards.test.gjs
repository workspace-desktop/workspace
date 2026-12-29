// The quick settings media model (watchMpris) against fake MPRIS players on a
// private bus: type checks on hostile values, position reads and Seeked, the
// seek and raise calls, the player cap, and no match rule left behind by
// player churn or by teardown.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/mpris-cards.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf?version=2.0';
import system from 'system';
import {
    watchMpris, buildMedia, MAX_PLAYERS, DESKTOP_INFO_CACHE_ENTRIES, playerAppInfo, playerHasContent,
} from '../media-core.js';

const dataDir = GLib.dir_make_tmp('mpris-cards-test-XXXXXX');
const applications = `${dataDir}/applications`;
const desktopFile = `${applications}/io.bassi.Amberol.desktop`;
GLib.setenv('XDG_DATA_HOME', dataDir, true);
GLib.mkdir_with_parents(applications, 0o700);
GLib.file_set_contents(desktopFile, '[Desktop Entry]\nType=Application\nName=Mock Amberol\nIcon=io.bassi.Amberol\nExec=/bin/true\n');

const spin = (ms) => {
    const end = Date.now() + ms;
    while (Date.now() < end) GLib.MainContext.default().iteration(false);
};
const until = (cond, ms = 3000) => {
    const end = Date.now() + ms;
    while (!cond() && Date.now() < end) GLib.MainContext.default().iteration(false);
    return cond();
};
const check = (c, m) => {
    if (!c) {
        printerr(`FAIL ${m}`);
        system.exit(1);
    }
    print(`ok ${m}`);
};
const bus = Gio.DBus.session;
let haveStats = true;
const rules = () => {
    if (!haveStats) return 0;
    try {
        return bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus.Debug.Stats',
            'GetConnectionStats', new GLib.Variant('(s)', [bus.get_unique_name()]), null, 0, -1, null)
            .deep_unpack()[0].MatchRules.deep_unpack();
    } catch (e) {
        haveStats = false;
        print('skip: no Debug.Stats on this bus');
        return 0;
    }
};
// The bus drops a match rule a moment after the subscription ended.
const settle = done => {
    for (let i = 0; i < 4 || (i < 40 && !done()); i++) {
        system.gc();
        spin(100);
    }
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
  <method name="Seek"><arg type="x" direction="in"/></method>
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
const rootIface = 'org.mpris.MediaPlayer2';
const playerIface = 'org.mpris.MediaPlayer2.Player';

// One fake player process: a connection of its own that owns names and serves
// `props` (interface -> name -> Variant). The interface XML only shapes the
// introspection; the getter returns whatever Variant the test put there, so a
// hostile player can answer with the wrong types.
function fakePlayer(props, { late = false } = {}) {
    const c = Gio.DBusConnection.new_for_address_sync(GLib.getenv('DBUS_SESSION_BUS_ADDRESS'),
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, null, null);
    const calls = [];
    const fail = new Set(); // methods that answer with an error
    const ids = [];
    const exportObject = () => ids.push(...node.interfaces.map((iface) => c.register_object('/org/mpris/MediaPlayer2', iface,
        (_c, _s, _p, ifaceName, method, params, inv) => {
            calls.push({ iface: ifaceName, method, args: params.deepUnpack() });
            if (fail.has(method)) inv.return_dbus_error('org.mpris.MediaPlayer2.Error.Failed', 'refused');
            else inv.return_value(null);
        },
        (_c, _s, _p, ifaceName, prop) => props[ifaceName]?.[prop] ?? null,
        null)));
    if (!late) exportObject();
    const dbus = (m, sig, args) => c.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', m,
        new GLib.Variant(sig, args), null, 0, -1, null);
    return {
        conn: c,
        calls,
        fail,
        props,
        exportObject,
        own: (n) => dbus('RequestName', '(su)', [n, 4]),
        release: (n) => dbus('ReleaseName', '(s)', [n]),
        changed: (changed) => c.emit_signal(null, '/org/mpris/MediaPlayer2', 'org.freedesktop.DBus.Properties',
            'PropertiesChanged', new GLib.Variant('(sa{sv}as)', ['org.mpris.MediaPlayer2.Player', changed, []])),
        seeked: (us) => c.emit_signal(null, '/org/mpris/MediaPlayer2', 'org.mpris.MediaPlayer2.Player', 'Seeked',
            new GLib.Variant('(x)', [us])),
        close: () => {
            for (const id of ids) c.unregister_object(id);
            c.close_sync(null);
        },
    };
}

const V = (t, v) => new GLib.Variant(t, v);
const goodMeta = () => V('a{sv}', {
    'mpris:trackid': V('o', '/org/example/track/1'),
    'mpris:length': V('x', 200e6),
    'mpris:artUrl': V('s', 'https://example.com/a.jpg'),
    'xesam:title': V('s', 'Song A'),
    'xesam:artist': V('as', ['One', 'Two']),
});
const good = fakePlayer({
    'org.mpris.MediaPlayer2': { Identity: V('s', 'Good Player'), DesktopEntry: V('s', 'good-player'), CanRaise: V('b', true) },
    'org.mpris.MediaPlayer2.Player': {
        PlaybackStatus: V('s', 'Playing'), Metadata: goodMeta(), Position: V('x', 30e6), Rate: V('d', 1),
        CanControl: V('b', true), CanPlay: V('b', true), CanPause: V('b', true), CanSeek: V('b', true),
        CanGoNext: V('b', false), CanGoPrevious: V('b', true),
    },
});
// Every value of the wrong type, and a root interface that is not there at all.
const bad = fakePlayer({
    'org.mpris.MediaPlayer2.Player': {
        PlaybackStatus: V('i', 3),
        Metadata: V('a{sv}', {
            'mpris:trackid': V('s', 'not a path'),
            'mpris:length': V('s', 'long'),
            'mpris:artUrl': V('s', 'javascript:alert(1)'),
            'xesam:title': V('i', 7),
            'xesam:artist': V('ai', [1, 2]),
        }),
        Rate: V('s', 'fast'),
        CanControl: V('s', 'yes'),
        CanSeek: V('i', 1),
    },
});

const errors = [];
const ctx = { Gio, GLib, logError: (e, m) => { errors.push(m); printerr(`${m} ${e}`); } };
let alive = true;
let open = false;
const cancel = new Gio.Cancellable();
const cleanups = [];
const life = { cancel, alive: () => alive, isOpen: () => open, onCleanup: (f) => cleanups.push(f) };
const events = [];
const players = () => watch.players;

good.own('org.mpris.MediaPlayer2.good');
spin(200);
const base = rules();
const watch = watchMpris(ctx, life, {
    added: (p) => events.push(['added', p.busName]),
    changed: (p) => events.push(['changed', p.busName]),
    removed: (p) => events.push(['removed', p.busName]),
});

// --- a conforming player, found through ListNames ------------------------------
check(until(() => players().get('org.mpris.MediaPlayer2.good')?.identity === 'Good Player'), 'existing player found, root read');
let g = players().get('org.mpris.MediaPlayer2.good');
check(g.title === 'Song A' && g.artists === 'One, Two', `title and artists (${g.title} / ${g.artists})`);
check(g.status === 'Playing' && g.length === 200e6 && g.trackId === '/org/example/track/1', 'status, length, trackid');
check(g.artUrl === 'https://example.com/a.jpg' && g.desktopEntry === 'good-player' && g.canRaise, 'art url, desktop entry, CanRaise');
check(g.canSeek && !g.canGoNext && g.canGoPrevious && g.canControl, 'capabilities');
check(until(() => g.posKnown && g.pos === 30e6), 'Position read once when the player appears');

// Position: read on request, then extrapolated from the time of that read.
good.props['org.mpris.MediaPlayer2.Player'].Position = V('x', 40e6);
g.refreshPosition();
check(until(() => g.pos === 40e6), 'a fresh Position read');
check(g.position(g.at + 300e3) === 40e6 + 300e3, `extrapolated while playing (${g.position(g.at + 300e3)})`);

// Seeked sets it directly.
good.seeked(120e6);
check(until(() => Math.abs(g.position() - 120e6) < 100e3), 'Seeked moves the position');

// A pause freezes it where it was, and with the panel open the position is re-read.
open = true;
good.props['org.mpris.MediaPlayer2.Player'].PlaybackStatus = V('s', 'Paused');
good.props['org.mpris.MediaPlayer2.Player'].Position = V('x', 125e6);
good.changed({ PlaybackStatus: V('s', 'Paused') });
check(until(() => g.status === 'Paused' && g.pos === 125e6), 'pause re-reads Position while open');
const frozen = g.position();
spin(200);
check(g.position() === frozen, 'paused position does not move');
open = false;

// A new track resets the position and re-reads the text.
good.changed({ Metadata: V('a{sv}', { 'mpris:trackid': V('o', '/org/example/track/2'), 'xesam:title': V('s', 'Song B') }) });
check(until(() => g.title === 'Song B'), 'metadata change seen');
check(g.pos === 0 && !g.posKnown && g.length === 0 && g.artists === '' && g.artUrl === '', 'new track: position unknown, length, artist, art cleared');

// A length that arrives late for the same track keeps the position.
good.changed({ Metadata: V('a{sv}', { 'mpris:trackid': V('o', '/org/example/track/2'), 'xesam:title': V('s', 'Song B'), 'mpris:length': V('x', 90e6) }) });
check(until(() => g.length === 90e6), 'late length seen');
g.seekTo(1);
check(until(() => g.pos === 1), 'seek moves the local position at once');
good.changed({ Metadata: V('a{sv}', { 'mpris:trackid': V('o', '/org/example/track/2'), 'xesam:title': V('s', 'Song B'), 'mpris:length': V('x', 95e6) }) });
check(until(() => g.length === 95e6) && g.pos === 1, 'a length change alone keeps the position');

// Huge text: the title is cut before it is cleaned, and only the first 16
// artists are read from a list of 5000.
good.changed({ Metadata: V('a{sv}', { 'mpris:trackid': V('o', '/org/example/track/2'), 'mpris:length': V('x', 95e6),
    'xesam:title': V('s', `Song\nC${' x'.repeat(200000)}`),
    'xesam:artist': V('as', Array.from({ length: 5000 }, (_, i) => `A${i}`)) }) });
check(until(() => g.title.startsWith('Song C')), 'huge metadata seen');
check(g.title.length <= 300 && !g.title.includes('\n'), `title cut to one line (${g.title.length})`);
const firstArtists = g.artists.split(', ');
check(firstArtists.length === 16 && firstArtists[0] === 'A0' && firstArtists[15] === 'A15', `first 16 artists (${firstArtists.length})`);

// Seeking sends SetPosition with the track id; without a length it does nothing.
good.calls.length = 0;
good.changed({ Metadata: goodMeta() });
check(until(() => g.length === 200e6), 'length back');
g.seekTo(50e6);
check(until(() => good.calls.some((c) => c.method === 'SetPosition')), 'SetPosition sent');
const sp = good.calls.find((c) => c.method === 'SetPosition');
check(sp.args[0] === '/org/example/track/1' && sp.args[1] === 50e6, `SetPosition args ${JSON.stringify(sp.args)}`);
g.seekTo(1e12);
check(until(() => good.calls.filter((c) => c.method === 'SetPosition').length === 2), 'second seek sent');
check(good.calls.filter((c) => c.method === 'SetPosition')[1].args[1] === 200e6, 'seek clamped to the length');

// A seek the player refuses reads Position again, so the bar goes back.
good.fail.add('SetPosition');
good.props['org.mpris.MediaPlayer2.Player'].Position = V('x', 30e6);
g.seekTo(80e6);
check(g.pos === 80e6, 'the bar moves at once');
check(until(() => g.pos === 30e6), 'a refused seek puts the bar back where the player is');
good.fail.delete('SetPosition');
check(errors.length === 1 && errors[0] === 'MPRIS SetPosition', `the refusal is logged (${errors.join('; ')})`);
errors.length = 0;

// Without a track id there is no seek at all: a relative Seek could move the next track.
good.changed({ Metadata: V('a{sv}', { 'xesam:title': V('s', 'No id'), 'mpris:length': V('x', 100e6) }) });
check(until(() => g.title === 'No id' && g.trackId === null && g.length === 100e6), 'a track without an id');
const sent = good.calls.length;
g.seekTo(20e6);
spin(200);
check(good.calls.length === sent && !g.posKnown, 'no seek sent without a track id');
good.changed({ Metadata: goodMeta() });
check(until(() => g.trackId === '/org/example/track/1'), 'track id back');
g.raise();
check(until(() => good.calls.some((c) => c.method === 'Raise' && c.iface === 'org.mpris.MediaPlayer2')), 'Raise on the root interface');

// --- a hostile player: wrong types everywhere ------------------------------------
{
    bad.own('org.mpris.MediaPlayer2.bad');
    check(until(() => players().has('org.mpris.MediaPlayer2.bad')), 'hostile player added');
    spin(300); // let its GetAll fail
    const b = players().get('org.mpris.MediaPlayer2.bad');
    check(b.status === 'Stopped' && b.title === '' && b.artists === '' && b.length === 0, 'wrong types fall back');
    check(b.trackId === null && b.artUrl === '' && b.rate === 1 && b.canControl === true && b.canSeek === false, 'trackid, art, rate, CanControl, CanSeek defaults');
    check(b.identity === '' && b.canRaise === false, 'no root interface: no name, no raise');
    b.seekTo(10e6);
    b.raise();
    spin(200);
    check(!bad.calls.some((c) => c.method === 'SetPosition' || c.method === 'Seek' || c.method === 'Raise'), 'no seek or raise without the capability');
    bad.seeked(5); // a valid Seeked from a hostile player is just a position
    bad.conn.emit_signal(null, '/org/mpris/MediaPlayer2', 'org.mpris.MediaPlayer2.Player', 'Seeked', V('(s)', ['x']));
    spin(200);
    check(b.pos === 5, 'a mistyped Seeked is ignored');
    check(errors.length === 0, `nothing logged for bad values (${errors.join('; ')})`);

    // --- leaving ---------------------------------------------------------------------
    bad.release('org.mpris.MediaPlayer2.bad');
    check(until(() => !players().has('org.mpris.MediaPlayer2.bad')), 'a released name removes the player');
    check(b.gone && events.some((e) => e[0] === 'removed' && e[1] === 'org.mpris.MediaPlayer2.bad'), 'removed reported, handle gone');
    const nChanged = events.length;
    bad.changed({ PlaybackStatus: V('s', 'Playing') });
    spin(200);
    check(events.length === nChanged, 'a gone player reports nothing');
}

// A windowless Flatpak can own its name before it serves the MPRIS object.
const amberolName = 'org.mpris.MediaPlayer2.io.bassi.Amberol';
const aliasName = 'org.mpris.MediaPlayer2.Amberol';
const background = fakePlayer({
    [rootIface]: { Identity: V('s', 'Amberol'), DesktopEntry: V('s', 'io.bassi.Amberol.desktop'), CanRaise: V('b', true) },
    [playerIface]: {
        PlaybackStatus: V('s', 'Stopped'), CanPlay: V('b', false),
        Metadata: V('a{sv}', { 'xesam:album': V('s', 'An album without a track title') }),
    },
}, { late: true });
background.own(aliasName);
check(until(() => players().has(aliasName)), 'windowless player name found before its object is ready');
check(!playerHasContent(players().get(aliasName)), 'a name without properties does not show an empty card');
spin(150);
background.exportObject();
check(until(() => players().get(aliasName)?.hasMetadata), 'late object supplies metadata without a property signal');
check(until(() => players().get(aliasName)?.canRaise), 'late object supplies DesktopEntry and CanRaise');
{
    const p = players().get(aliasName);
    check(playerHasContent(p) && !p.title && !p.canPlay, 'metadata alone shows a card with no window');
    const info = playerAppInfo(ctx, p);
    check(info?.get_display_name() === 'Mock Amberol', 'DesktopEntry supplies the app name');
    check(info?.get_icon().to_string() === 'io.bassi.Amberol', 'DesktopEntry supplies the app icon');
    p.activate();
    check(until(() => background.calls.length === 1 && background.calls[0].method === 'Raise'), 'clicking a windowless player calls Raise');

    // A Core with an unrelated window using the same app id, and a window from
    // the MPRIS bus peer. Neither needs a real Wayland connection.
    const iface = Gio.DBusNodeInfo.new_for_xml(`<node><interface name="org.workspacedesktop.Windows1">
        <property name="Windows" type="aa{sv}" access="read"/>
        <method name="Activate"><arg type="u" direction="in"/><arg type="u" direction="in"/></method>
    </interface></node>`).interfaces[0];
    const pid = new Gio.Credentials().get_unix_pid();
    const activated = [];
    const win = (id, ownerPid) => ({ id: V('u', id), pid: V('u', ownerPid), app_id: V('s', 'io.bassi.Amberol') });
    const windows = [win(7, pid), win(8, 1)];
    const reg = background.conn.register_object('/org/workspacedesktop/Windows', iface,
        (_c, _s, _p, _i, _m, args, inv) => { activated.push(args.deepUnpack()); inv.return_value(null); },
        () => V('aa{sv}', windows), null);
    background.own('org.workspacedesktop.Core');
    p.activate();
    check(until(() => activated.length === 1 && activated[0][0] === 7), 'click focuses a window owned by the player');
    spin(100);
    check(background.calls.length === 1, 'focusing a window does not also call Raise');
    windows.shift();
    check(playerHasContent(p), 'the card stays visible after the player window closes');
    p.activate();
    check(until(() => background.calls.length === 2 && background.calls[1].method === 'Raise'), 'click calls Raise after the player window closes');
    check(activated.length === 1, 'the other process with the same app id is ignored');
    background.release('org.workspacedesktop.Core');
    background.conn.unregister_object(reg);
}
delete background.props[rootIface].DesktopEntry;
background.props[playerIface].PlaybackStatus = V('s', 'Playing');
background.props[playerIface].Metadata = V('a{sv}', {});
const instanceName = `${amberolName}.instance-123`;
background.own(instanceName);
check(until(() => players().get(instanceName)?.canRaise), 'Flatpak-style name discovered without DesktopEntry');
{
    const p = players().get(instanceName);
    check(playerHasContent(p) && !p.hasMetadata && !p.canPlay, 'playing alone shows a card with no window or metadata');
    check(playerAppInfo(ctx, p)?.get_display_name() === 'Mock Amberol', 'full bus id resolves the Flatpak desktop file');
    background.changed({ PlaybackStatus: V('s', 'Stopped'), Metadata: V('a{sv}', {
        'mpris:trackid': V('o', '/org/mpris/MediaPlayer2/TrackList/NoTrack'),
    }) });
    check(until(() => !playerHasContent(p)), 'a stopped player with only NoTrack hides');
}
background.close();
check(until(() => !players().has(aliasName) && !players().has(instanceName)), 'windowless players are removed when their bus connection closes');

// Desktop-file lookups are cached (hits and misses) with a bounded LRU limit.
{
    let calls = 0;
    const fakeGio = {
        DesktopAppInfo: {
            new: (id) => {
                calls++;
                return id === 'hit.desktop' ? { get_display_name: () => 'Hit App' } : null;
            },
        },
    };
    const fakeCtx = { Gio: fakeGio };
    check(playerAppInfo(fakeCtx, { desktopEntry: 'hit.desktop', busName: 'org.mpris.MediaPlayer2.hit' })?.get_display_name() === 'Hit App',
        'desktop cache resolves a hit');
    check(playerAppInfo(fakeCtx, { desktopEntry: 'hit.desktop', busName: 'org.mpris.MediaPlayer2.hit.instance-2' })?.get_display_name() === 'Hit App',
        'desktop cache serves repeated hits without re-reading');
    check(calls === 1, `desktop hit looked up once (${calls})`);

    check(playerAppInfo(fakeCtx, { desktopEntry: '', busName: 'org.mpris.MediaPlayer2.missing.instance-1' }) === null,
        'desktop cache resolves a miss');
    const afterFirstMiss = calls;
    check(playerAppInfo(fakeCtx, { desktopEntry: '', busName: 'org.mpris.MediaPlayer2.missing.instance-2' }) === null,
        'desktop cache serves repeated misses without re-reading');
    check(calls === afterFirstMiss, `desktop miss cached (${calls} vs ${afterFirstMiss})`);

    // Exceed the LRU bound so the earliest hit is evicted and re-read.
    for (let i = 0; i < DESKTOP_INFO_CACHE_ENTRIES + 5; i++) {
        playerAppInfo(fakeCtx, { desktopEntry: '', busName: `org.mpris.MediaPlayer2.evict${i}` });
    }
    const beforeEvictedHit = calls;
    check(playerAppInfo(fakeCtx, { desktopEntry: 'hit.desktop', busName: 'org.mpris.MediaPlayer2.hit' })?.get_display_name() === 'Hit App',
        'desktop cache re-reads after LRU eviction');
    check(calls === beforeEvictedHit + 1, `desktop cache bound evicted old entry (${calls - beforeEvictedHit} lookup)`);
}

// Initial-read retries are bounded and stop when a player never answers, or as
// soon as PropertiesChanged arrives.
{
    const active = new Map();
    const addedDelays = [];
    const origAdd = GLib.timeout_add.bind(GLib);
    const origRemove = GLib.source_remove.bind(GLib);
    const trackedGLib = new Proxy(GLib, {
        get(target, prop) {
            if (prop === 'timeout_add') {
                return (prio, ms, cb) => {
                    addedDelays.push(ms);
                    let id = 0;
                    id = origAdd(prio, ms, () => {
                        const keep = cb();
                        if (!keep) active.delete(id);
                        return keep;
                    });
                    active.set(id, ms);
                    return id;
                };
            }
            if (prop === 'source_remove') {
                return (id) => {
                    active.delete(id);
                    return origRemove(id);
                };
            }
            const v = target[prop];
            return typeof v === 'function' ? v.bind(target) : v;
        },
    });
    const retryCleanups = [];
    let retryAlive = true;
    const retryLife = {
        cancel: new Gio.Cancellable(),
        alive: () => retryAlive,
        isOpen: () => false,
        onCleanup: (f) => retryCleanups.push(f),
    };
    const retryWatch = watchMpris({ Gio, GLib: trackedGLib, logError: ctx.logError }, retryLife,
        { added: () => {}, changed: () => {}, removed: () => {} }, { retryDelays: [20, 40, 60] });

    const silent = fakePlayer({}, { late: true });
    const silentName = 'org.mpris.MediaPlayer2.silent';
    silent.own(silentName);
    check(until(() => retryWatch.players.has(silentName)), 'silent player tracked for bounded retry');
    spin(260);
    const silentRetries = addedDelays.filter((ms) => ms === 20 || ms === 40 || ms === 60);
    check(silentRetries.length === 3 && active.size === 0,
        `silent player stops retrying after bound (${silentRetries.length} retries, ${active.size} active timers)`);
    silent.close();
    check(until(() => !retryWatch.players.has(silentName)), 'silent player removed');
    retryAlive = false;
    retryLife.cancel.cancel();
    for (const f of retryCleanups.reverse()) f();

    const earlyCleanups = [];
    let earlyAlive = true;
    const earlyLife = {
        cancel: new Gio.Cancellable(),
        alive: () => earlyAlive,
        isOpen: () => false,
        onCleanup: (f) => earlyCleanups.push(f),
    };
    const earlyWatch = watchMpris({ Gio, GLib: trackedGLib, logError: ctx.logError }, earlyLife,
        { added: () => {}, changed: () => {}, removed: () => {} }, { retryDelays: [2000] });
    const lateSig = fakePlayer({
        [rootIface]: { Identity: V('s', 'Early Signal'), DesktopEntry: V('s', 'io.bassi.Amberol'), CanRaise: V('b', true) },
        [playerIface]: { PlaybackStatus: V('s', 'Playing'), Metadata: V('a{sv}', { 'xesam:title': V('s', 'Live') }) },
    }, { late: true });
    const lateSigName = 'org.mpris.MediaPlayer2.latesig';
    lateSig.own(lateSigName);
    check(until(() => earlyWatch.players.has(lateSigName)), 'late signaling player added');
    check(active.size === 1, `retry timer armed before signal (${active.size})`);
    lateSig.exportObject();
    lateSig.changed({ PlaybackStatus: V('s', 'Playing'), Metadata: V('a{sv}', { 'xesam:title': V('s', 'Live') }) });
    check(until(() => earlyWatch.players.get(lateSigName)?.identity === 'Early Signal', 800),
        'PropertiesChanged reads root metadata without waiting for the retry timer');
    check(active.size === 0, `PropertiesChanged cancels the pending retry timer (${active.size})`);
    lateSig.close();
    earlyAlive = false;
    earlyLife.cancel.cancel();
    for (const f of earlyCleanups.reverse()) f();
    check(active.size === 0, `retry watcher cleanup leaves no timer (${active.size})`);
}

// A bus that fails to list its names is asked again, and an answer that was on its
// way does not undo a change that came after it.
{
    let failures = 2;
    let hold = false;
    const held = [];
    const slowBus = new Proxy(bus, {
        get(target, prop) {
            const v = target[prop];
            if (prop !== 'call') return typeof v === 'function' ? v.bind(target) : v;
            return (...args) => {
                const done = args.pop();
                const [, , , method, params] = args;
                if (method === 'ListNames' && failures > 0) {
                    failures--;
                    GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                        done({ call_finish: () => { throw new Error('no answer'); } }, null);
                        return GLib.SOURCE_REMOVE;
                    });
                    return;
                }
                const late = hold && method === 'GetAll' && params.deepUnpack()[0] === playerIface;
                target.call(...args, (c, res) => {
                    if (late) held.push(() => done(c, res));
                    else done(c, res);
                });
            };
        },
    });
    const title = (text) => V('a{sv}', { 'xesam:title': V('s', text) });
    const player = fakePlayer({ [playerIface]: { PlaybackStatus: V('s', 'Playing'), Metadata: title('Old') } });
    const name = 'org.mpris.MediaPlayer2.race';
    player.own(name);
    const slowCleanups = [];
    let slowAlive = true;
    const slowLife = { cancel: new Gio.Cancellable(), alive: () => slowAlive, isOpen: () => false, onCleanup: (f) => slowCleanups.push(f) };
    const logged = [];
    const slowGio = new Proxy(Gio, { get: (target, prop) => (prop === 'DBus' ? { session: slowBus } : target[prop]) });
    const slowWatch = watchMpris({ Gio: slowGio, GLib, logError: (_e, m) => logged.push(m) }, slowLife,
        { added: () => {}, changed: () => {}, removed: () => {} }, { retryDelays: [20, 40] });
    check(until(() => slowWatch.players.get(name)?.title === 'Old'), 'a running player is found after two failed lists');
    check(failures === 0 && logged.length === 2, `each failure is logged (${logged.join('; ')})`);

    hold = true;
    player.conn.emit_signal(null, '/org/mpris/MediaPlayer2', 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
        V('(sa{sv}as)', [playerIface, {}, ['Rate']]));
    check(until(() => held.length === 1), 'an invalidated property reads all of them');
    player.props[playerIface].Metadata = title('New');
    player.changed({ Metadata: title('New') });
    check(until(() => slowWatch.players.get(name).title === 'New'), 'a change arrives meanwhile');
    held.shift()();
    check(slowWatch.players.get(name).title === 'New', 'the older answer does not bring the old track back');
    slowAlive = false;
    slowLife.cancel.cancel();
    for (const f of slowCleanups.reverse()) f();
    player.close();
}

// --- the cap and churn ------------------------------------------------------------
const many = [];
for (let i = 0; i < MAX_PLAYERS + 3; i++) {
    many.push(`org.mpris.MediaPlayer2.many${i}`);
    bad.own(many[i]);
}
check(until(() => players().size === MAX_PLAYERS), `capped at ${MAX_PLAYERS}`);
spin(300);
check(players().size === MAX_PLAYERS, 'no more than the cap');
const shown = many.filter((n) => players().has(n));
bad.release(shown[0]);
check(until(() => players().size === MAX_PLAYERS && !players().has(shown[0])), 'a free slot goes to a waiting player');
for (const n of many) bad.release(n);
check(until(() => players().size === 1), 'only the first player is left');
for (let round = 0; round < 3; round++) {
    for (let i = 0; i < 5; i++) bad.own(`org.mpris.MediaPlayer2.churn${i}`);
    check(until(() => players().size === 6), `churn round ${round} added`);
    for (let i = 0; i < 5; i++) bad.release(`org.mpris.MediaPlayer2.churn${i}`);
    check(until(() => players().size === 1), `churn round ${round} removed`);
}
// Rapid NameOwnerChanged storms coalesce so transient names get no subscription.
{
    let subscriptions = 0;
    const subscribe = bus.signal_subscribe;
    bus.signal_subscribe = function (...args) {
        subscriptions++;
        return subscribe.apply(this, args);
    };
    try {
        for (let i = 0; i < 40; i++) {
            bad.own('org.mpris.MediaPlayer2.flap');
            bad.release('org.mpris.MediaPlayer2.flap');
        }
        for (let i = 0; i < 20; i++) bad.own(`org.mpris.MediaPlayer2.burst${i}`);
        for (let i = 0; i < 20; i++) bad.release(`org.mpris.MediaPlayer2.burst${i}`);
        spin(150);
        check(subscriptions === 0, `transient name-owner storm creates no subscription (${subscriptions})`);
    } finally {
        delete bus.signal_subscribe;
    }
}
settle(() => rules() - base <= 3);
const afterChurn = rules();
// The watcher's NameOwnerChanged rule and the two of the player left.
check(!haveStats || afterChurn - base <= 3, `match rules do not grow with churn (base ${base}, now ${afterChurn})`);

// --- teardown ---------------------------------------------------------------------
alive = false;
cancel.cancel();
for (const f of cleanups.reverse()) f();
check(players().size === 0 && g.gone, 'teardown drops every player');
const nEvents = events.length;
good.changed({ PlaybackStatus: V('s', 'Playing') });
good.own('org.mpris.MediaPlayer2.late');
spin(300);
check(events.length === nEvents, 'nothing reported after teardown');
g = null;
settle(() => rules() <= base);
check(!haveStats || rules() <= base, `teardown leaves no match rule (base ${base}, now ${rules()})`);

// --- buildMedia: position ticks, close flush, and art texture release -------------
{
    const imgType = { EMPTY: 0, ICON_NAME: 1, GICON: 2, PAINTABLE: 3 };
    class FakeWidget {
        constructor(o = {}) {
            this._visible = o.visible ?? true;
            this._children = [];
        }
        append(w) { this._children.push(w); }
        remove(w) { const i = this._children.indexOf(w); if (i >= 0) this._children.splice(i, 1); }
        reorder_child_after() {}
        add_css_class() {}
        remove_css_class() {}
        set_visible(v) { this._visible = !!v; }
        get_visible() { return this._visible; }
        set_size_request() {}
        get_scale_factor() { return 1; }
        set_child(w) { this._child = w; }
        set_tooltip_text(t) { this._tooltip = t; }
        get_tooltip_text() { return this._tooltip ?? null; }
        set_icon_name(n) { this._icon = n; }
        set_sensitive(s) { this._sens = !!s; }
        set_can_target() {}
        set_focusable() {}
        update_property() {}
        connect() { return 1; }
        disconnect() {}
    }
    class FakeLabel extends FakeWidget {
        constructor(o = {}) { super(o); this._label = o.label ?? ''; }
        get_label() { return this._label; }
        set_label(s) { this._label = s; }
    }
    class FakeInscription extends FakeWidget {
        constructor(o = {}) { super(o); this._text = o.text ?? ''; this._min = o.min_chars ?? 0; this._nat = o.nat_chars ?? 0; }
        get_text() { return this._text; }
        set_text(s) { this._text = s; }
        get_min_chars() { return this._min; }
        set_min_chars(n) { this._min = n; }
        get_nat_chars() { return this._nat; }
        set_nat_chars(n) { this._nat = n; }
    }
    class FakeImage extends FakeWidget {
        constructor(o = {}) { super(o); this._type = imgType.EMPTY; this._paintable = null; }
        set_from_gicon(g) { this._paintable = null; this._gicon = g; this._type = imgType.GICON; }
        set_from_icon_name(n) { this._paintable = null; this._icon = n; this._type = imgType.ICON_NAME; }
        set_from_paintable(p) { this._paintable = p; this._type = p ? imgType.PAINTABLE : imgType.EMPTY; }
        set_pixel_size() {}
        get_storage_type() { return this._type; }
        clear() { this._paintable = null; this._gicon = null; this._type = imgType.EMPTY; }
    }
    class FakeAdjustment {
        constructor(o = {}) { this._upper = o.upper ?? 1; this._value = 0; }
        get_upper() { return this._upper; }
        set_upper(v) { this._upper = v; }
        set_value(v) { this._value = v; }
    }
    const fakeGtk = {
        Box: FakeWidget,
        Button: FakeWidget,
        ScrolledWindow: FakeWidget,
        Scale: FakeWidget,
        Label: FakeLabel,
        Inscription: FakeInscription,
        Image: FakeImage,
        Adjustment: FakeAdjustment,
        Orientation: { VERTICAL: 1, HORIZONTAL: 0 },
        PolicyType: { NEVER: 2 },
        Overflow: { HIDDEN: 1 },
        Align: { CENTER: 3, START: 1 },
        AccessibleProperty: { LABEL: 0 },
        ImageType: imgType,
    };

    const artPath = `${dataDir}/cover.png`;
    const pb = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, 64, 64);
    pb.fill(0x3584e4ff);
    pb.savev(artPath, 'png', [], []);
    const artUri = GLib.filename_to_uri(artPath, null);

    let texCreated = 0;
    let texFreed = 0;
    const texFinalizer = new FinalizationRegistry(() => { texFreed++; });
    const origMemTexNew = Gdk.MemoryTexture.new;
    Gdk.MemoryTexture.new = function (...args) {
        const t = origMemTexNew.apply(this, args);
        texCreated++;
        texFinalizer.register(t, texCreated);
        return t;
    };

    const bmTimers = new Map();
    let bmFlushClosed = 0;
    let bmOpen = false;
    let bmAlive = true;
    const bmOpenHooks = [];
    const bmCloseHooks = [];
    const bmCleanups = [];
    const bmCtx = {
        Gtk: fakeGtk,
        Gdk,
        Gio,
        GLib,
        logError: ctx.logError,
        timeoutAdd: (ms, cb) => {
            let id = 0;
            id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
                if (ms === 50 && !bmOpen) bmFlushClosed++;
                const keep = cb();
                if (!keep) bmTimers.delete(id);
                return keep;
            });
            bmTimers.set(id, ms);
            return id;
        },
        timeoutRemove: (id) => {
            if (bmTimers.delete(id)) GLib.source_remove(id);
        },
    };
    const bmLife = {
        cancel: new Gio.Cancellable(),
        alive: () => bmAlive,
        isOpen: () => bmOpen,
        close: () => {},
        onOpen: (f) => bmOpenHooks.push(f),
        onClose: (f) => bmCloseHooks.push(f),
        onCleanup: (f) => bmCleanups.push(f),
    };
    const setBmOpen = (v) => {
        if (bmOpen === v) return;
        bmOpen = v;
        for (const f of (v ? bmOpenHooks : bmCloseHooks)) f();
    };
    const hasTickTimer = () => [...bmTimers.values()].includes(1000);
    const gcDrain = () => {
        for (let i = 0; i < 4; i++) {
            system.gc();
            Promise.resolve().then(() => {});
            spin(60);
        }
    };

    try {
        buildMedia(bmCtx, bmLife);
        const mp = fakePlayer({
            [rootIface]: { Identity: V('s', 'Card Player'), DesktopEntry: V('s', 'io.bassi.Amberol'), CanRaise: V('b', true) },
            [playerIface]: {
                PlaybackStatus: V('s', 'Playing'),
                Metadata: V('a{sv}', {
                    'mpris:trackid': V('o', '/t/1'),
                    'xesam:title': V('s', 'Card Song'),
                    'mpris:length': V('x', 180e6),
                    'mpris:artUrl': V('s', artUri),
                }),
                Position: V('x', 10e6),
                Rate: V('d', 1),
                CanControl: V('b', true),
                CanPlay: V('b', true),
                CanPause: V('b', true),
            },
        });
        const cardName = 'org.mpris.MediaPlayer2.cardtest';
        mp.own(cardName);
        spin(250);
        check(!hasTickTimer() && texCreated === 0, 'closed quick settings starts no tick timer and loads no art');

        setBmOpen(true);
        check(until(() => hasTickTimer() && texCreated === 1), 'opening starts the position tick and loads album art');

        mp.props[playerIface].Rate = V('d', 0);
        mp.changed({ Rate: V('d', 0) });
        check(until(() => !hasTickTimer()), 'position tick stops when playback rate is zero');

        mp.props[playerIface].Rate = V('d', 1);
        mp.props[playerIface].Position = V('x', 180e6);
        mp.changed({ Rate: V('d', 1) });
        spin(180);
        check(!hasTickTimer(), 'position tick stops when playback reaches track length');

        mp.props[playerIface].Position = V('x', 20e6);
        mp.changed({ Metadata: V('a{sv}', {
            'mpris:trackid': V('o', '/t/2'),
            'xesam:title': V('s', 'Card Song 2'),
            'mpris:length': V('x', 180e6),
            'mpris:artUrl': V('s', artUri),
        }) });
        spin(10);
        setBmOpen(false);
        spin(120);
        check(bmFlushClosed === 0 && !hasTickTimer(), 'closing cancels the pending render flush and tick timer');

        setBmOpen(true);
        spin(120);
        mp.props[playerIface].PlaybackStatus = V('s', 'Stopped');
        mp.props[playerIface].CanPlay = V('b', false);
        mp.props[playerIface].Metadata = V('a{sv}', { 'mpris:trackid': V('o', '/org/mpris/MediaPlayer2/TrackList/NoTrack') });
        mp.changed(mp.props[playerIface]);
        spin(150);
        gcDrain();
        check(texCreated - texFreed === 0, `hiding a card releases its album art texture (${texCreated - texFreed} live)`);

        mp.props[playerIface].PlaybackStatus = V('s', 'Paused');
        mp.props[playerIface].CanPlay = V('b', true);
        mp.props[playerIface].Metadata = V('a{sv}', {
            'mpris:trackid': V('o', '/t/3'),
            'xesam:title': V('s', 'Card Song 3'),
            'mpris:artUrl': V('s', artUri),
        });
        mp.changed(mp.props[playerIface]);
        check(until(() => texCreated === 2), 'showing the card again reloads album art');
        mp.release(cardName);
        spin(150);
        gcDrain();
        check(texCreated - texFreed === 0, `removing a card releases its album art texture (${texCreated - texFreed} live)`);

        mp.close();
        bmAlive = false;
        bmLife.cancel.cancel();
        for (const f of bmCleanups.reverse()) f();
        check(bmTimers.size === 0, `buildMedia cleanup leaves no timer (${bmTimers.size})`);
    } finally {
        Gdk.MemoryTexture.new = origMemTexNew;
        GLib.unlink(artPath);
    }
}

good.close();
bad.close();
GLib.unlink(desktopFile);
GLib.rmdir(applications);
GLib.rmdir(dataDir);
print('mpris-cards: all checks passed');
