// The Media widget on two bars at once, with a player that hangs, playerctld, and at
// every text size and bar thickness.
// Run: python3 desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/media-bars.test.gjs

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Graphene from 'gi://Graphene';
import Gio from 'gi://Gio';
import system from 'system';
import { snapshotEntries } from '../menuentry.js';
import { browser } from '../../workspace-theme/tests/broadway-browser.js';
import { check, findAll, http, httpArtUrl, httpServer, makeBar, matchRules, songPlayer, spin, until } from './media-fixture.js';

const baseRules = matchRules();
const bar = makeBar();
const { ext, timers: activeTimers } = bar;
const titleLabel = bar.part('media-bar-title');
const pillBtn = bar.part('media-bar-btn');
const waveArea = bar.part('media-bar-wave');

// --- a player that never answers, and one that repeats another ---------------------
const hungConn = Gio.DBusConnection.new_for_address_sync(
    GLib.getenv('DBUS_SESSION_BUS_ADDRESS'),
    Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
    null, null
);
const unanswered = [];
hungConn.register_object('/org/mpris/MediaPlayer2', Gio.DBusNodeInfo.new_for_xml(
    '<node><interface name="org.freedesktop.DBus.Properties"><method name="GetAll"><arg type="s" direction="in"/>'
    + '<arg type="a{sv}" direction="out"/></method></interface></node>').interfaces[0],
    (_c, _s, _p, _i, _m, _a, inv) => unanswered.push(inv), null, null);
hungConn.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName',
    new GLib.Variant('(su)', ['org.mpris.MediaPlayer2.hung', 4]), null, 0, -1, null);
check(until(() => unanswered.length > 0), 'the hanging player was asked');
const asked = Date.now();
spin(600);
check(!ext.widget.get_visible() && ext.contextMenu()[0].id === 'empty', 'a player that does not answer gets no button');

const media1 = songPlayer({ identity: 'Music', title: 'Shared Song', art: httpArtUrl });
media1.own('org.mpris.MediaPlayer2.playerctld');
spin(300);
check(!ext.widget.get_visible(), 'playerctld alone shows nothing');
media1.own('org.mpris.MediaPlayer2.music');
check(until(() => titleLabel.get_label() === 'Shared Song'), 'the player behind it shows');
check(ext.contextMenu().filter((e) => e.label.startsWith('Pin')).length === 1, 'and only once in the menu');

// --- two bars ----------------------------------------------------------------------
const second = makeBar({ size: 48 });
const secondTitle = second.part('media-bar-title');
const secondArt = second.part('media-bar-art').get_first_child();
check(until(() => secondTitle.get_label() === 'Shared Song' && secondArt.get_storage_type() === Gtk.ImageType.PAINTABLE),
    'a second bar shows the same player and cover');
pillBtn.emit('clicked');
second.part('media-bar-btn').emit('clicked');
spin(400);
check(http.hits === 1, `two bars and two popovers load a cover once (${http.hits})`);
const popovers = [bar, second].map((b) => findAll(b.part('media-bar-btn'), (w) => w instanceof Gtk.Popover)[0]);
for (const p of popovers) {
    const shown = findAll(p, (w) => w.has_css_class?.('qs-media-card') && w.get_visible());
    check(shown.length === 1, `one card, not one more for playerctld (${shown.length})`);
}

const media2 = songPlayer({ identity: 'Video', title: 'Paused Video', status: 'Paused', id: '/org/example/2' });
media2.own('org.mpris.MediaPlayer2.video');
const row = (b, start) => b.ext.contextMenu().find((e) => e.label.startsWith(start));
check(until(() => row(bar, 'Pin Video') && row(second, 'Pin Video')), 'both menus offer the second player');
row(bar, 'Pin Video').activate();
check(titleLabel.get_label() === 'Paused Video' && secondTitle.get_label() === 'Paused Video', 'a pin holds on both bars');
check(Boolean(row(second, 'Unpin Video')), 'the other bar can take it back');
const pinnedCards = popovers.map((p) => findAll(p, (w) => w.has_css_class?.('pinned')).length);
check(pinnedCards.join() === '1,1', `both open popovers mark it (${pinnedCards})`);
for (const p of popovers) p.popdown();
row(second, 'Unpin Video').activate();
check(titleLabel.get_label() === 'Shared Song' && !row(bar, 'Unpin'), 'and it is gone on both');

// The rows of the menu stay where they are while the players change places.
const pinRows = () => snapshotEntries(ext.contextMenu()).filter((e) => /^(un)?pin:/.test(e.id)).map((e) => e.id).join();
const rowsBefore = pinRows();
media1.changed({ PlaybackStatus: new GLib.Variant('s', 'Paused') });
media2.changed({ PlaybackStatus: new GLib.Variant('s', 'Playing') });
check(until(() => titleLabel.get_label() === 'Paused Video'), 'the player that plays now leads');
check(pinRows() === rowsBefore, 'its row has not moved');
media2.release('org.mpris.MediaPlayer2.video');
media1.changed({ PlaybackStatus: new GLib.Variant('s', 'Playing') });
check(until(() => titleLabel.get_label() === 'Shared Song'), 'back to the first player');

// --- the wave ----------------------------------------------------------------------
// Nothing answers the display's frames yet, which is what a bar gets that nobody sees.
let steps = 0;
const queueDraw = waveArea.queue_draw;
waveArea.queue_draw = function () {
    steps++;
    queueDraw.call(this);
};
steps = 0;
spin(2000);
// GTK stops waiting after a second and draws once, so a step a second is its own.
check(steps <= 3 && activeTimers.size <= 1, `no frames, and the wave stands still (${steps} steps, ${activeTimers.size} timers)`);
browser().catch((e) => printerr(`the display's browser: ${e}`));
until(() => steps > 0);
steps = 0;
const from = GLib.get_monotonic_time();
until(() => steps === 20, 10_000);
const rate = steps * 1e6 / (GLib.get_monotonic_time() - from);
check(rate > 3 && rate <= 21, `at most 20 steps a second while it plays (${rate.toFixed(1)})`);
media1.changed({ PlaybackStatus: new GLib.Variant('s', 'Paused') });
spin(300);
steps = 0;
spin(400);
check(steps === 0 && activeTimers.size === 0, `a paused player costs nothing (${steps} steps, ${activeTimers.size} timers)`);

// --- the thickness of the bar --------------------------------------------------------
const gtkSettings = Gtk.Settings.get_default();
const wrong = [];
const lines = new Set();
for (const font of ['Adwaita Sans 11', 'Noto Sans 11']) {
    for (const scale of [0.5, 1, 1.25, 1.5, 2, 3]) {
        gtkSettings.gtk_font_name = font;
        gtkSettings.gtk_xft_dpi = Math.round(96 * 1024 * scale);
        spin(120); // the widget waits for the last of these changes
        for (const [size, edge] of [0, 16, 20, 24, 26, 32, 34, 36, 40, 46, 48, 56].flatMap((n) => ['top', 'bottom', 'left', 'right'].map((e) => [n, e]))) {
            second.reshape(size, edge);
            const thick = size || 32;
            const early = second.thickness();
            spin(20);
            const got = second.thickness();
            if (early !== thick || got !== thick) wrong.push(`${font} x${scale} ${edge} ${size}: ${early}, ${got}`);
            if (edge !== 'top') continue;
            // The text is inside the bar too, not cut off by it.
            const text = second.part('media-bar-text').measure(Gtk.Orientation.VERTICAL, -1)[1];
            if (text > thick) wrong.push(`${font} x${scale} ${size}: text ${text}`);
            if (scale === 1.25) lines.add(`${size}:${second.part('media-bar-artist').get_visible() ? 2 : 1}`);
        }
    }
}
check(wrong.length === 0, `the widget never makes the bar thicker (${wrong.length}: ${wrong.slice(0, 6).join('; ')})`);
check(lines.has('56:2') && lines.has('36:1') && lines.has('0:1'), `two lines only where they fit (${[...lines].join(' ')})`);
second.reshape(56, 'left');
spin(200);
const middle = secondArt.compute_point(second.win, new Graphene.Point({ x: secondArt.get_width() / 2, y: 0 }))[1].x;
check(Math.abs(middle - second.win.get_width() / 2) <= 1, `the cover sits in the middle of a side bar (${middle})`);
second.reshape(26, 'top');
gtkSettings.gtk_xft_dpi = 3 * 96 * 1024;
spin(400);
check(secondTitle.get_text() === 'Shared Song · Band' && secondTitle.measure(Gtk.Orientation.VERTICAL, -1)[1] <= 26,
    `text three times as large still shows on the thinnest bar (${secondTitle.measure(Gtk.Orientation.VERTICAL, -1)[1]} px)`);

// The hanging player's first call has run out by now.
until(() => Date.now() - asked > 6000, 6000);
check(ext.contextMenu().every((e) => !e.id.includes('hung')), 'the hanging player never got a row in the menu');
media1.release('org.mpris.MediaPlayer2.music');
check(until(() => !ext.widget.get_visible()), 'nor does it keep the button once the other player left');

// Teardown leaves zero timers and drops every D-Bus match rule.
second.end();
check(secondArt.get_storage_type() === Gtk.ImageType.EMPTY, 'the bar that left shows no cover');
bar.end();
httpServer.disconnect();
spin(200);
check(activeTimers.size === 0 && second.timers.size === 0, `cleanup leaves zero timers (${activeTimers.size})`);
check(matchRules() <= baseRules, `cleanup drops every match rule (${matchRules()} vs ${baseRules})`);
print('media-bars: all checks passed');
system.exit(0);
