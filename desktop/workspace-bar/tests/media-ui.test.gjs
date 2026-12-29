// GTK4 integration test for the bar Media extension: cover art, stacked title
// and artist, bar-size/edge adaptation, click popover controls, player pinning,
// and timer / match-rule cleanup.
// Run: python3 desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/media-ui.test.gjs

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';
import { snapshotEntries } from '../menuentry.js';
import {
    PLAYER_IFACE, ROOT_IFACE, artUrl, check, findAll, http, httpArtUrl, httpServer, makeBar, makeFakePlayer, matchRules,
    songPlayer, spin, tmpDir, until,
} from './media-fixture.js';

const baseRules = matchRules();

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

const bar = makeBar();
const { ext, timers: activeTimers } = bar;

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
check(until(() => titleLabel.get_label() === 'HTTP Art Track' && http.hits >= 1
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
bar.reshape(56);
spin(80);
check(pillBtn.has_css_class('media-bar-tall'), '56 px bar switches to tall size class');
check(artistLabel.get_visible(), '56 px bar keeps two-line stacked labels');

// Compact bar (28 px) collapses to a single line.
bar.reshape(28);
spin(80);
check(pillBtn.has_css_class('media-bar-compact'), '28 px bar switches to compact size class');
check(!artistLabel.get_visible(), '28 px bar hides second line');
check(titleLabel.get_label() === 'Out of Control · Zorro, Lupus Nocte', 'compact bar joins title and artist');

// Vertical bar hides text box and keeps art + waveform.
bar.reshape(40, 'left');
spin(80);
check(pillBtn.has_css_class('media-bar-vertical'), 'left bar applies vertical class');
check(!textBox.is_visible(), 'vertical bar hides text block');

// Restore default top 36 px bar.
bar.reshape(36, 'top');
spin(80);
check(textBox.is_visible() && artistLabel.get_visible(), 'restored top bar shows stacked text again');

// Opening the popover shows the media card with transport controls and seek bar.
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

// Closing the popover stops its timers.
popover.popdown();
spin(150);
check(!popover.get_visible(), 'popover closes cleanly');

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

// The pin buttons follow the players that come and go while the popover is open.
{
    const one = songPlayer({ identity: 'One', title: 'First', id: '/org/example/one' });
    const two = songPlayer({ identity: 'Two', title: 'Second', id: '/org/example/two', status: 'Paused' });
    one.own('org.mpris.MediaPlayer2.one');
    check(until(() => ext.widget.get_visible() && titleLabel.get_label() === 'First'), 'one player shows');
    pillBtn.emit('clicked');
    check(until(() => popover.get_visible() && cardInfo().length === 1), 'its card opens');
    const pins = () => cardInfo().map((c) => c.pinBtn.get_visible());
    check(!pins()[0], 'one player alone has no pin button');
    two.own('org.mpris.MediaPlayer2.two');
    check(until(() => pins().length === 2 && pins().every(Boolean)), 'with a second one both have it');
    two.release('org.mpris.MediaPlayer2.two');
    check(until(() => pins().length === 1 && !pins()[0]), 'and it goes with that one');
    popover.popdown();
    check(until(() => !popover.get_visible()), 'the popover closes');

    // The player's last content goes, and the click comes before the bar shows it.
    const song = one.props[PLAYER_IFACE];
    one.changed({
        PlaybackStatus: new GLib.Variant('s', 'Stopped'), Metadata: new GLib.Variant('a{sv}', {}), CanPlay: new GLib.Variant('b', false),
    });
    check(until(() => !ext.contextMenu().some((e) => e.id.startsWith('pin:'))) && ext.widget.get_visible(),
        'the player has nothing left and the bar still shows it');
    pillBtn.emit('clicked');
    check(!popover.get_visible(), 'a click without a card opens nothing');
    one.changed({ PlaybackStatus: song.PlaybackStatus, Metadata: song.Metadata, CanPlay: song.CanPlay });
    check(until(() => ext.widget.get_visible() && titleLabel.get_label() === 'First'), 'the player is back');
    spin(150);
    check(!popover.get_visible(), 'and the popover stays closed');
    one.release('org.mpris.MediaPlayer2.one');
    check(until(() => !ext.widget.get_visible()), 'the bar hides again');
}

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
    && dupPinEntries[0].id.startsWith('pin:org.mpris.MediaPlayer2.chromium.instance301:')
    && dupPinEntries[1].id.startsWith('pin:org.mpris.MediaPlayer2.chromium.instance302:'),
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
    && dupSwapped[dupPinIdx]?.id === dupOpened[dupPinIdx]?.id,
    'a pin row keeps its place when the players change theirs');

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
bar.end();
httpServer.disconnect();
spin(200);
check(activeTimers.size === 0, `cleanup leaves zero timers (${activeTimers.size})`);
check(matchRules() <= baseRules, `cleanup drops every match rule (${matchRules()} vs ${baseRules})`);
print('media-ui: all checks passed');
system.exit(0);
