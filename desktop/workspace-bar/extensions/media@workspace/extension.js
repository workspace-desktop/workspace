// Media: MPRIS2 now-playing pill for the bar.
// Shows rounded square album art, stacked track title and artist, and a four-bar
// accent waveform. Clicking opens a popover with playback controls, seek bar,
// and every active player; middle-clicking toggles play/pause; right-clicking
// opens quick playback and player-pinning actions. Hides when no player runs.
//
// The players, covers, cards and the pin come from ../../media-core.js.

import { onAccentChange } from '../../../workspace-theme/accent.js';
import { barPopover, positionAway } from '../../popover.js';
import {
    MPRIS_PREFIX,
    PROPS_IFACE,
    clampText,
    mediaCards,
    playerCover,
    playerHasContent,
    playerName,
    sharedArt,
    sharedPin,
    watchMpris,
} from '../../media-core.js';

const RENDER_MS = 100;
// From one drawn wave to asking for the next. The screen's frame after it makes it about 50 ms.
const WAVE_MS = 40;
const WAVE_BAR_COUNT = 4;
const TITLE_MAX_CHARS = 22;
const COMPACT_MAX_CHARS = 30;
const MENU_SUFFIX_MAX = 32;
const SIZE_CLASSES = ['media-bar-compact', 'media-bar-default', 'media-bar-tall', 'media-bar-vertical'];

// Layout metrics for the bar pill across the bar's sizes (the editor goes down to
// 16 px) and vertical side bars. Size 0 is the bar's own default, 32. `stacked` allows
// two lines of text. Pure function so tests can check every preset headlessly.
export function mediaBarMetrics(barSize, barEdge = 'top') {
    const size = Number.isFinite(barSize) && barSize > 0 ? Math.round(barSize) : 32;
    const vertical = barEdge === 'left' || barEdge === 'right';
    if (vertical) {
        const artPx = Math.max(1, Math.min(32, size - 6)); // 3 px of padding on both sides
        return {
            size,
            vertical: true,
            stacked: false,
            artPx,
            gap: 4,
            waveWidth: Math.min(16, artPx),
            waveHeight: 12,
            barWidth: 2.4,
            barGap: 1.8,
            sizeClass: 'media-bar-vertical',
        };
    }
    if (size >= 46) {
        const artPx = Math.min(40, Math.max(32, size - 14));
        return {
            size,
            vertical: false,
            stacked: true,
            artPx,
            gap: 10,
            waveWidth: 22,
            waveHeight: 20,
            barWidth: 3.2,
            barGap: 2.4,
            sizeClass: 'media-bar-tall',
        };
    }
    if (size >= 34) {
        const artPx = Math.min(32, Math.max(26, size - 8));
        return {
            size,
            vertical: false,
            stacked: true,
            artPx,
            gap: 8,
            waveWidth: 18,
            waveHeight: 16,
            barWidth: 2.8,
            barGap: 2.0,
            sizeClass: 'media-bar-default',
        };
    }
    const artPx = Math.max(1, Math.min(24, size - (size < 24 ? 4 : 6))); // the pill has 2 px above and below
    return {
        size,
        vertical: false,
        stacked: false,
        artPx,
        gap: 6,
        waveWidth: 16,
        waveHeight: Math.min(13, artPx),
        barWidth: 2.4,
        barGap: 1.8,
        sizeClass: 'media-bar-compact',
    };
}

// Four normalized bar heights in [0.22, 1.0]. Paused shows low resting bars;
// reduced animations keeps a calm static silhouette with no timer wakeups.
export function waveformLevels(phaseSec, playing, reduced = false) {
    if (!playing) return [0.28, 0.28, 0.28, 0.28];
    if (reduced) return [0.46, 0.92, 0.62, 0.80];
    const t = Number.isFinite(phaseSec) ? phaseSec : 0;
    const params = [
        [2.9, 0.2, 5.1, 0.9],
        [3.6, 1.5, 6.2, 2.1],
        [2.5, 2.8, 4.7, 0.4],
        [3.2, 4.1, 5.8, 3.0],
    ];
    return params.map(([f1, p1, f2, p2]) => {
        const v = 0.56 + 0.28 * Math.sin(t * f1 + p1) + 0.16 * Math.sin(t * f2 + p2);
        return Math.min(1, Math.max(0.22, v));
    });
}

function drawRoundedBar(cr, x, y, w, h) {
    const r = Math.min(w / 2, h / 2);
    cr.newSubPath();
    cr.arc(x + w - r, y + r, r, -Math.PI / 2, 0);
    cr.arc(x + w - r, y + h - r, r, 0, Math.PI / 2);
    cr.arc(x + r, y + h - r, r, Math.PI / 2, Math.PI);
    cr.arc(x + r, y + r, r, Math.PI, Math.PI * 1.5);
    cr.closePath();
    cr.fill();
}

export function enable(ctx) {
    const { Gtk, GLib, Gio } = ctx;
    const V = Gtk.Orientation.VERTICAL;

    let disposed = false;
    const openHooks = [];
    const closeHooks = [];
    let popover = null;
    let popoverOpen = false;
    let cards = null; // the popover's, from its first opening on
    let active = null; // the player on the bar
    const life = {
        cancel: new Gio.Cancellable(),
        alive: () => !disposed,
        isOpen: () => popoverOpen,
        close: () => popover?.popdown(),
        onOpen: (fn) => openHooks.push(fn),
        onClose: (fn) => closeHooks.push(fn),
        onCleanup: (fn) => ctx.onCleanup(fn),
    };
    ctx.onCleanup(() => {
        disposed = true;
        popoverOpen = false;
        life.cancel.cancel();
    });

    const root = new Gtk.Box({ visible: false });
    root.add_css_class('media-bar-root');
    const pill = new Gtk.Button({ has_frame: false });
    pill.add_css_class('flat');
    pill.add_css_class('media-bar-btn');
    root.append(pill);

    let metrics = mediaBarMetrics(ctx.barSize, ctx.barEdge);
    const content = new Gtk.Box({ halign: Gtk.Align.CENTER });
    const artFrame = new Gtk.Box({ overflow: Gtk.Overflow.HIDDEN, valign: Gtk.Align.CENTER, halign: Gtk.Align.CENTER });
    artFrame.add_css_class('media-bar-art');
    const artImage = new Gtk.Image({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
    artFrame.append(artImage);
    const cover = playerCover(ctx, sharedArt(ctx, life), {
        image: artImage,
        frame: artFrame,
        side: () => metrics.artPx,
        iconSide: (own) => Math.min(metrics.artPx, Math.max(14, Math.round(metrics.artPx * (own ? 0.72 : 0.56)))),
    });

    const label = (cls) => {
        const l = new Gtk.Label({ single_line_mode: true, xalign: 0, ellipsize: 3 /* Pango.EllipsizeMode.END */,
            max_width_chars: TITLE_MAX_CHARS });
        l.add_css_class(cls);
        return l;
    };
    const titleLabel = label('media-bar-title');
    const artistLabel = label('media-bar-artist');
    const textBox = new Gtk.Box({ orientation: V, valign: Gtk.Align.CENTER });
    textBox.add_css_class('media-bar-text');
    textBox.append(titleLabel);
    textBox.append(artistLabel);
    // A view without a scrollbar never asks for the height of its text, so the
    // text cannot make the bar thicker, not even for the frame before fitText runs.
    const textView = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.NEVER,
        vscrollbar_policy: Gtk.PolicyType.EXTERNAL, propagate_natural_width: true, can_target: false,
        can_focus: false, child: textBox });

    let playing = false;
    let reducedAnim = Gtk.Settings.get_default()?.gtk_enable_animations === false;
    let waveStartUs = 0;
    let waveTimer = 0;
    const wave = new Gtk.DrawingArea({ valign: Gtk.Align.CENTER, halign: Gtk.Align.CENTER });
    wave.add_css_class('media-bar-wave');
    // Each drawn wave asks for the next one. The compositor sends no frames to a bar
    // nobody sees (hidden, under a fullscreen window), so nothing is drawn there and
    // no timer runs.
    const stepWave = () => {
        if (waveTimer || !playing || reducedAnim || !wave.get_mapped()) return;
        waveTimer = ctx.timeoutAdd(WAVE_MS, () => {
            waveTimer = 0;
            if (playing && wave.get_mapped()) wave.queue_draw();
            return GLib.SOURCE_REMOVE;
        });
    };
    const stopWave = () => {
        ctx.timeoutRemove(waveTimer);
        waveTimer = 0;
    };
    wave.set_draw_func((area, cr, width, height) => {
        const phaseSec = waveStartUs ? (GLib.get_monotonic_time() - waveStartUs) / 1e6 : 0;
        const levels = waveformLevels(phaseSec, playing, reducedAnim);
        const rgba = area.get_color();
        cr.setSourceRGBA(rgba.red, rgba.green, rgba.blue, rgba.alpha * (playing ? 1.0 : 0.48));
        const bw = metrics.barWidth;
        const gap = metrics.barGap;
        const startX = (width - WAVE_BAR_COUNT * bw - (WAVE_BAR_COUNT - 1) * gap) / 2;
        const maxH = Math.min(height, metrics.waveHeight);
        const bottomY = (height + maxH) / 2;
        for (let i = 0; i < WAVE_BAR_COUNT; i++) {
            const bh = Math.max(bw, maxH * levels[i]);
            drawRoundedBar(cr, startX + i * (bw + gap), bottomY - bh, bw, bh);
        }
        stepWave();
    });
    ctx.connect(wave, 'unmap', stopWave);
    // One read, no match rule. The compositor may be absent.
    Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', PROPS_IFACE, 'Get',
        new GLib.Variant('(ss)', ['org.workspacedesktop.Core1', 'ReducedAnimations']), new GLib.VariantType('(v)'),
        Gio.DBusCallFlags.NO_AUTO_START, 500, life.cancel, (c, res) => {
            try {
                if (c.call_finish(res).deepUnpack()[0].deepUnpack() === true) reducedAnim = true;
            } catch (e) { /* no compositor, or the widget left */ }
        });

    content.append(artFrame);
    content.append(textView);
    content.append(wave);
    pill.set_child(content);

    const applyBarLayout = () => {
        metrics = mediaBarMetrics(ctx.barSize, ctx.barEdge);
        for (const cls of SIZE_CLASSES) pill.remove_css_class(cls);
        pill.add_css_class(metrics.sizeClass);
        content.set_orientation(metrics.vertical ? V : Gtk.Orientation.HORIZONTAL);
        content.set_spacing(metrics.gap);
        pill.set_hexpand(metrics.vertical); // as wide as the bar, with the cover in the middle
        artFrame.set_size_request(metrics.artPx, metrics.artPx);
        textView.set_visible(!metrics.vertical);
        wave.set_size_request(metrics.waveWidth, metrics.waveHeight);
        popover?.set_position(positionAway(Gtk, ctx.barEdge));
    };

    // Two lines when they fit the bar at the user's text size, else `line` alone,
    // and that one smaller where even it is too tall.
    const heightOf = (w) => w.measure(V, -1)[1];
    let fitted = '';
    const fitText = (title, artist, line) => {
        const state = () => [metrics.size, metrics.sizeClass, title, artist, line, heightOf(titleLabel)].join('\n');
        if (fitted === state()) return;
        const room = metrics.size - (heightOf(pill) - heightOf(content));
        titleLabel.set_text(title);
        artistLabel.set_text(artist);
        artistLabel.set_visible(!!artist);
        const two = metrics.stacked && heightOf(titleLabel) + heightOf(artistLabel) <= room;
        titleLabel.set_max_width_chars(two ? TITLE_MAX_CHARS : COMPACT_MAX_CHARS);
        if (!two) {
            artistLabel.set_visible(false);
            titleLabel.set_text(line);
            const full = heightOf(titleLabel);
            const percent = Math.max(1, Math.floor(((room - 1) / full) * 100));
            if (full > room)
                titleLabel.set_markup(`<span size="${percent}%">${GLib.markup_escape_text(line, -1)}</span>`);
        }
        fitted = state();
    };

    const watch = watchMpris(ctx, life, {
        added: (p) => {
            cards?.add(p);
            render();
        },
        changed: (p) => {
            cards?.change(p);
            queueRender();
        },
        removed: (p) => {
            pin.left(p);
            cards?.remove(p);
            render();
        },
    });
    const shownPlayers = () => [...watch.players.values()].filter(playerHasContent);
    const pin = sharedPin(ctx, life, GLib.build_filenamev([ctx.dataDir, 'pinned-player']), () => {
        cards?.renderAll();
        render();
    });
    const togglePin = (p) => {
        if (pin.find(shownPlayers()) === p) pin.set(null);
        else if (!p.gone) pin.set(p);
    };

    const render = () => {
        if (disposed) return;
        const p = pin.order(shownPlayers())[0] ?? null;
        const wasPlaying = playing;
        active = p;
        playing = p?.status === 'Playing';
        root.set_visible(!!p);
        if (!p) {
            cover.clear();
            return;
        }
        const appName = playerName(ctx, p);
        const primary = p.title || appName;
        const secondary = p.artists || (p.title ? appName : '');
        if (!metrics.vertical) fitText(primary, secondary, [primary, p.artists].filter(Boolean).join(' · '));

        const stateWord = playing ? 'Playing' : p.status === 'Stopped' ? 'Stopped' : 'Paused';
        const summary = secondary ? `${primary}, ${secondary}` : primary;
        pill.set_tooltip_text(`${summary} (${stateWord})`);
        pill.update_property([Gtk.AccessibleProperty.LABEL], [`${summary}, ${stateWord}. Media controls`]);
        cover.load(p, true);
        if (playing !== wasPlaying) {
            if (playing) waveStartUs = GLib.get_monotonic_time();
            else stopWave();
            wave.queue_draw();
        }
    };

    // Coalesce bursty PropertiesChanged floods so a noisy player costs at most
    // one render per RENDER_MS.
    let renderTimer = 0;
    const queueRender = () => {
        if (renderTimer || disposed) return;
        renderTimer = ctx.timeoutAdd(RENDER_MS, () => {
            renderTimer = 0;
            render();
            return GLib.SOURCE_REMOVE;
        });
    };

    let cardShows = false;
    const closed = () => {
        if (!popoverOpen) return;
        popoverOpen = false;
        for (const fn of closeHooks) fn();
    };
    const buildPopover = () => {
        popover = barPopover(Gtk);
        for (const cls of ['workspace-menu', 'quick-settings', 'media-bar-popover']) popover.add_css_class(cls);
        cards = mediaCards(ctx, life, {
            height: 400,
            order: pin.order,
            pin: {
                busName: () => pin.find(shownPlayers())?.busName,
                offered: () => shownPlayers().length > 1,
                toggle: togglePin,
            },
            laidOut: (any) => {
                cardShows = any;
                if (!any) popover.popdown();
            },
        });
        for (const p of watch.players.values()) cards.add(p);
        life.onOpen(watch.refreshPositions);
        cards.widget.add_css_class('media-bar-popover-stack');
        popover.set_child(cards.widget);
        popover.set_parent(pill);
        ctx.connect(popover, 'closed', closed);
    };
    ctx.connect(pill, 'clicked', () => {
        if (!active) return;
        if (!popover) buildPopover();
        if (popover.get_visible()) {
            popover.popdown();
            return;
        }
        popover.set_position(positionAway(Gtk, ctx.barEdge));
        popoverOpen = true;
        for (const fn of openHooks) fn();
        // The player can leave between the last render and the click.
        if (cardShows) popover.popup();
        else closed();
    });

    const playPause = (p) => {
        const method = p.status === 'Playing' ? 'Pause' : 'Play';
        if (p.status === 'Playing' ? p.canPause : p.canPlay) p.call(method);
    };
    const mid = new Gtk.GestureClick({ button: 2 });
    ctx.connect(mid, 'released', () => {
        if (active) playPause(active);
    });
    pill.add_controller(mid);

    applyBarLayout();
    ctx.onBarChanged(() => {
        applyBarLayout();
        render();
    });
    ctx.connect(pill, 'map', () => {
        fitted = ''; // its style is known now
        render();
    });
    ctx.connect(pill, 'notify::scale-factor', queueRender);
    const settings = Gtk.Settings.get_default();
    for (const name of ['gtk-font-name', 'gtk-xft-dpi']) ctx.connect(settings, `notify::${name}`, queueRender);
    ctx.onCleanup(onAccentChange(render));
    ctx.onCleanup(() => {
        stopWave();
        ctx.timeoutRemove(renderTimer);
        cover.dispose();
        popover?.popdown();
        popover?.unparent();
        popover = null;
    });

    return {
        widget: root,
        contextMenu: () => {
            const entries = [];
            const add = (id, p, label, activate) => entries.push({ id: `${id}:${p.busName}:${p.seq}`, label, activate });
            if (active) {
                const p = active;
                if (p.status === 'Playing' && p.canPause) add('pause', p, 'Pause', () => p.call('Pause'));
                if (p.status !== 'Playing' && p.canPlay) add('play', p, 'Play', () => p.call('Play'));
                if (p.canGoPrevious) add('previous', p, 'Previous track', () => p.call('Previous'));
                if (p.canGoNext) add('next', p, 'Next track', () => p.call('Next'));
            }
            // In the order the players came, so no row moves while the menu is open.
            const list = shownPlayers().sort((a, b) => a.seq - b.seq);
            const pinned = pin.find(list);
            const names = list.map((p) => playerName(ctx, p));
            const used = new Map();
            list.forEach((p, i) => {
                let name = names[i];
                if (names.filter((n) => n === name).length > 1) {
                    const own = clampText(p.title) || p.busName.slice(MPRIS_PREFIX.length);
                    name += ` · ${own.length > MENU_SUFFIX_MAX ? `${own.slice(0, MENU_SUFFIX_MAX - 1)}…` : own}`;
                }
                const nth = (used.get(name) ?? 0) + 1;
                used.set(name, nth);
                if (nth > 1) name += ` (${nth})`;
                if (p === pinned) add('unpin', p, `Unpin ${name}`, () => togglePin(p));
                else add('pin', p, `Pin ${name}`, () => togglePin(p));
            });
            return entries.length ? entries : [{ id: 'empty', label: 'No media players running', activate: () => {} }];
        },
    };
}

export function disable() {}
