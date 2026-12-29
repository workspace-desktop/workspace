// The media players' tracker against fake MPRIS players on a private bus, and the
// line reader the long-lived children use against a real pipe.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/media.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { lineSplitter } from '../subprocess.js';
import { playerHasContent, watchMpris } from '../media-core.js';

const spin = (ms) => { const end = Date.now() + ms; while (Date.now() < end) GLib.MainContext.default().iteration(false); };
const bus = Gio.DBus.session;
const statsRaw = () => bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus.Debug.Stats', 'GetConnectionStats', new GLib.Variant('(s)', [bus.get_unique_name()]), null, 0, -1, null).deep_unpack()[0]['MatchRules'].deep_unpack();
// dbus-daemon builds without the Stats interface skip the match rule checks.
let haveStats = true;
const stats = () => {
  if (!haveStats) return 0;
  try { return statsRaw(); } catch (e) { haveStats = false; print('skip: no Debug.Stats on this bus'); return 0; }
};
const check = (c, m) => { if (!c) { printerr('FAIL ' + m); imports.system.exit(1); } print('ok ' + m); };

// A 10 000 byte line between short ones is dropped, read the way lineChild reads.
{
  const p = Gio.Subprocess.new(['sh', '-c', 'printf "a\\nbb\\n"; head -c 10000 /dev/zero | tr "\\0" x; printf "\\nok\\n"'], Gio.SubprocessFlags.STDOUT_PIPE);
  const got = [];
  const feed = lineSplitter(4096, (b) => got.push(new TextDecoder().decode(b)));
  const s = p.get_stdout_pipe();
  let done = false;
  const rd = () => s.read_bytes_async(8192, GLib.PRIORITY_DEFAULT_IDLE, null, (st, res) => {
    const bytes = st.read_bytes_finish(res);
    if (bytes.get_size() === 0) { done = true; return; }
    feed(bytes.toArray()); rd();
  });
  rd();
  while (!done) GLib.MainContext.default().iteration(true);
  check(JSON.stringify(got) === '["a","bb","ok"]', 'pipe lines ' + JSON.stringify(got));
}

const xml = '<node><interface name="org.mpris.MediaPlayer2.Player"><property name="PlaybackStatus" type="s" access="read"/><property name="Metadata" type="a{sv}" access="read"/></interface></node>';
const iface = Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0];
const conn2 = Gio.DBusConnection.new_for_address_sync(GLib.getenv('DBUS_SESSION_BUS_ADDRESS'), Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, null, null);
let status = 'Playing', title = 'Song A';
const meta = () => new GLib.Variant('a{sv}', { 'xesam:title': new GLib.Variant('s', title) });
conn2.register_object('/org/mpris/MediaPlayer2', iface, null, (c, s, p, i, prop) => prop === 'PlaybackStatus' ? new GLib.Variant('s', status) : meta(), null);
const own = (name) => conn2.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName', new GLib.Variant('(su)', [name, 4]), null, 0, -1, null);
const release = (name) => conn2.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ReleaseName', new GLib.Variant('(s)', [name]), null, 0, -1, null);
const emit = (changed, invalid = []) => conn2.emit_signal(null, '/org/mpris/MediaPlayer2', 'org.freedesktop.DBus.Properties', 'PropertiesChanged', new GLib.Variant('(sa{sv}as)', ['org.mpris.MediaPlayer2.Player', changed, invalid]));

// What a widget sees: the players with something to show, by title.
const cleanups = [];
let alive = true;
const life = { cancel: new Gio.Cancellable(), alive: () => alive, isOpen: () => false, onCleanup: (f) => cleanups.push(f) };
const shown = () => [...watch.players.values()].filter(playerHasContent).map((p) => p.title).join();

// A player that is already up when the bar starts (ListNames path).
own('org.mpris.MediaPlayer2.early');
spin(200);
const base = stats();
const watch = watchMpris({ Gio, GLib, logError: (e, m) => printerr(m + ' ' + e) }, life,
  { added: () => {}, changed: () => {}, removed: () => {} });
spin(500);
check(shown() === 'Song A', 'early player listed: ' + shown());
const withOne = stats();

title = 'Song B';
emit({ Metadata: meta() });
spin(200);
check(shown() === 'Song B', 'changed metadata shown');

title = 'Song C';
emit({}, ['Metadata']);
spin(200);
check(shown() === 'Song C', 'invalidated metadata re-read');

// playerctld repeats the player it follows. It must not show as a second one.
for (const relay of ['playerctld', 'playerctld.instance7']) own(`org.mpris.MediaPlayer2.${relay}`);
spin(300);
check(watch.players.size === 1 && stats() === withOne, `playerctld is left out: ${[...watch.players.keys()]}`);
for (const relay of ['playerctld', 'playerctld.instance7']) release(`org.mpris.MediaPlayer2.${relay}`);

// Player churn. Names come and go, and match rules must not pile up.
for (let i = 0; i < 20; i++) {
  own(`org.mpris.MediaPlayer2.fake.instance${i}`);
  spin(70);
  release(`org.mpris.MediaPlayer2.fake.instance${i}`);
  spin(30);
}
spin(500);
if (haveStats) check(stats() === withOne, `match rules after churn ${stats()} vs ${withOne}`);
release('org.mpris.MediaPlayer2.early');
spin(200);
check(watch.players.size === 0, 'gone once the player leaves');
if (haveStats) check(stats() === withOne - 2, `player's rules dropped ${stats()} vs ${withOne}`);

// A player that takes its name before it exports the object. It has nothing to
// show until the retry a second later finds it.
const connect = () => Gio.DBusConnection.new_for_address_sync(GLib.getenv('DBUS_SESSION_BUS_ADDRESS'), Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, null, null);
const ownOn = (c, name) => c.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName', new GLib.Variant('(su)', [name, 4]), null, 0, -1, null);
const conn3 = connect();
ownOn(conn3, 'org.mpris.MediaPlayer2.late');
spin(300);
check(watch.players.size === 1 && shown() === '', 'known but not shown before its object answers');
title = 'Late Song';
conn3.register_object('/org/mpris/MediaPlayer2', iface, null, (c, s, p, i, prop) => prop === 'PlaybackStatus' ? new GLib.Variant('s', status) : meta(), null);
spin(1500);
check(shown() === 'Late Song', `a failed first read is retried: ${shown()}`);

// A player that says its title changed and does not answer is asked again, without
// another signal from it.
{
  const c = connect();
  let refuse = false, name = 'One';
  c.register_object('/org/mpris/MediaPlayer2', Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.freedesktop.DBus.Properties"><method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method></interface></node>').interfaces[0],
    (_c, _s, _p, _i, _m, _args, inv) => {
      if (refuse) inv.return_dbus_error('org.freedesktop.DBus.Error.Failed', 'busy');
      else inv.return_value(new GLib.Variant('(a{sv})', [{ Metadata: new GLib.Variant('a{sv}', { 'xesam:title': new GLib.Variant('s', name) }), PlaybackStatus: new GLib.Variant('s', 'Playing') }]));
    }, null, null);
  ownOn(c, 'org.mpris.MediaPlayer2.busy');
  spin(300);
  check(shown() === 'Late Song,One', `it is there: ${shown()}`);
  for (const next of ['Two', 'Three']) {
    refuse = true;
    c.emit_signal(null, '/org/mpris/MediaPlayer2', 'org.freedesktop.DBus.Properties', 'PropertiesChanged', new GLib.Variant('(sa{sv}as)', ['org.mpris.MediaPlayer2.Player', {}, ['Metadata']]));
    spin(200);
    refuse = false;
    name = next;
    spin(1200);
    check(shown() === `Late Song,${next}`, `asked again: ${shown()}`);
  }
  c.close_sync(null);
  spin(200);
  check(shown() === 'Late Song', 'gone with its connection');
}

// A player that takes a call and never answers has nothing to show, and is asked one
// question at a time however often it signals.
const hung = connect();
const held = [];
hung.register_object('/org/mpris/MediaPlayer2', Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.freedesktop.DBus.Properties"><method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method></interface></node>').interfaces[0],
  (_c, _s, _p, _i, _m, args, inv) => held.push([args.deepUnpack()[0], inv]), null, null);
ownOn(hung, 'org.mpris.MediaPlayer2.hung');
spin(300);
for (let i = 0; i < 20; i++) hung.emit_signal(null, '/org/mpris/MediaPlayer2', 'org.freedesktop.DBus.Properties', 'PropertiesChanged', new GLib.Variant('(sa{sv}as)', ['org.mpris.MediaPlayer2.Player', {}, ['Metadata']]));
spin(5500);
check(shown() === 'Late Song', `a player that never answers is not shown: ${shown()}`);
const asked = held.filter(([i]) => i === 'org.mpris.MediaPlayer2.Player').length;
check(asked >= 1 && asked <= 3, `and is asked again only after the last call ran out (${asked})`);

alive = false;
life.cancel.cancel();
for (const f of cleanups) f();
spin(200);
if (haveStats) check(stats() <= base, `all rules dropped after cleanup ${stats()} vs ${base}`);
imports.system.exit(0);
