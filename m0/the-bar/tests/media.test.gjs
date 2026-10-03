// The media extension against a fake MPRIS player on a private bus, and the
// line reader the long-lived children use against a real pipe.
// Run: dbus-run-session -- gjs -m m0/the-bar/tests/media.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { lineSplitter } from '../extensions/system-control@theshell/extension.js';
import * as media from '../extensions/media@theshell/extension.js';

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

// Just enough of Gtk for the media widget, so no display is needed.
const labels = [];
class W { constructor(o = {}) { this.visible = o.visible ?? true; } append() {} add_css_class() {} set_visible(v) { this.visible = v; } set_label(l) { this.text = l; } set_icon_name(n) { this.icon = n; } set_max_width_chars() {} }
class L extends W { constructor(o) { super(o); labels.push(this); } }
const Gtk = { Box: W, Button: W, Label: L };
const cleanups = [];
const ctx = { Gtk, GLib, Gio, dataDir: GLib.dir_make_tmp('media-test-XXXXXX'), connect: () => 0, onCleanup: (f) => cleanups.push(f), logError: (e, m) => printerr(m + ' ' + e),
  timeoutAdd: (ms, cb) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, cb) };

const xml = '<node><interface name="org.mpris.MediaPlayer2.Player"><property name="PlaybackStatus" type="s" access="read"/><property name="Metadata" type="a{sv}" access="read"/></interface></node>';
const iface = Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0];
const conn2 = Gio.DBusConnection.new_for_address_sync(GLib.getenv('DBUS_SESSION_BUS_ADDRESS'), Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, null, null);
let status = 'Playing', title = 'Song A';
const meta = () => new GLib.Variant('a{sv}', { 'xesam:title': new GLib.Variant('s', title) });
conn2.register_object('/org/mpris/MediaPlayer2', iface, null, (c, s, p, i, prop) => prop === 'PlaybackStatus' ? new GLib.Variant('s', status) : meta(), null);
const own = (name) => conn2.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName', new GLib.Variant('(su)', [name, 4]), null, 0, -1, null);
const release = (name) => conn2.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ReleaseName', new GLib.Variant('(s)', [name]), null, 0, -1, null);
const emit = (changed, invalid = []) => conn2.emit_signal(null, '/org/mpris/MediaPlayer2', 'org.freedesktop.DBus.Properties', 'PropertiesChanged', new GLib.Variant('(sa{sv}as)', ['org.mpris.MediaPlayer2.Player', changed, invalid]));

// A player that is already up when the bar starts (ListNames path).
own('org.mpris.MediaPlayer2.early');
spin(200);
const base = stats();
const res = media.enable(ctx);
const label = labels[0];
spin(500);
check(res.widget.visible && label.text === 'Song A', 'early player listed: ' + label.text);
const withOne = stats();

title = 'Song B';
emit({ Metadata: meta() });
spin(400);
check(label.text === 'Song B', 'changed metadata shown');

title = 'Song C';
emit({}, ['Metadata']);
spin(400);
check(label.text === 'Song C', 'invalidated metadata re-read');

// Player churn. Names come and go, and match rules must not pile up.
for (let i = 0; i < 20; i++) {
  own(`org.mpris.MediaPlayer2.fake.instance${i}`);
  spin(30);
  release(`org.mpris.MediaPlayer2.fake.instance${i}`);
  spin(30);
}
spin(500);
if (haveStats) check(stats() === withOne, `match rules after churn ${stats()} vs ${withOne}`);
release('org.mpris.MediaPlayer2.early');
spin(400);
check(!res.widget.visible, 'hidden once the player leaves');
if (haveStats) check(stats() <= withOne - 1, `player's rule dropped ${stats()} vs ${withOne}`);
// A player that takes its name before it exports the object. The first read
// fails, and the retry a second later finds it.
const conn3 = Gio.DBusConnection.new_for_address_sync(GLib.getenv('DBUS_SESSION_BUS_ADDRESS'), Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, null, null);
conn3.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName', new GLib.Variant('(su)', ['org.mpris.MediaPlayer2.late', 4]), null, 0, -1, null);
spin(300);
check(res.widget.visible && label.text === 'late', `shown by name before its object answers: ${label.text}`);
title = 'Late Song';
conn3.register_object('/org/mpris/MediaPlayer2', iface, null, (c, s, p, i, prop) => prop === 'PlaybackStatus' ? new GLib.Variant('s', status) : meta(), null);
spin(1500);
check(label.text === 'Late Song', `a failed first read is retried: ${label.text}`);

for (const f of cleanups) f();
spin(200);
if (haveStats) check(stats() <= base, `all rules dropped after cleanup ${stats()} vs ${base}`);
imports.system.exit(0);
