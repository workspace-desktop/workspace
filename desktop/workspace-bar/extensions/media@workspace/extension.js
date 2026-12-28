// Media: MPRIS2 now-playing pill for the bar.
// Shows rounded square album art, stacked track title and artist, and a four-bar
// accent waveform. Clicking opens a popover with playback controls, seek bar,
// and every active player; middle-clicking toggles play/pause; right-clicking
// opens quick playback and player-pinning actions. Hides when no player runs.
//
// Properties follow explicit signal_subscribe / signal_unsubscribe rather than
// Gio.DBusProxy so bus match rules drop the instant a player leaves (browsers
// publish a fresh bus name on every launch).

import { currentAccentName, desktopAppIconWith, onAccentChange } from '../../../workspace-theme/accent.js';
import { barPopover, positionAway } from '../../popover.js';
import { Lru as LruCache } from '../../dash-model.js';
import {
    MPRIS_PREFIX,
    MPRIS_NS,
    MPRIS_PATH,
    ROOT_IFACE,
    PLAYER_IFACE,
    PROPS_IFACE,
    MPRIS_CALL_MS,
    MAX_PLAYERS,
    DESKTOP_INFO_CACHE_ENTRIES,
    artLoader,
    buildMediaCard,
    clampText,
    extrapolatePosition,
    focusPlayerWindow,
    mediaArtUrl,
    orderPlayers,
    playerAppInfo,
    playerBusId,
    playerHasContent,
    readPlayerPropsFromLookup,
    sandboxCheck,
    variantNumber,
} from '../../media-core.js';

const RENDER_MS = 100;
const FETCH_RETRY_MS = [1000, 2000, 4000, 8000];
const MAX_WAITING = 64;
const WAVE_FRAME_US = 50_000; // 20 fps while playing and presented; frame-clock driven
const WAVE_BAR_COUNT = 4;
const TITLE_MAX_CHARS = 22;
const COMPACT_MAX_CHARS = 30;
const MENU_SUFFIX_MAX = 32;
const SIZE_CLASSES = ['media-bar-compact', 'media-bar-default', 'media-bar-tall', 'media-bar-vertical'];
const PLAYER_PROP_KEYS = new Set([
    'PlaybackStatus', 'Metadata', 'Rate', 'CanControl',
    'CanPlay', 'CanPause', 'CanGoNext', 'CanGoPrevious', 'CanSeek',
]);

// Layout metrics for the bar pill across shipped bar sizes (26 px to 56 px) and
// vertical side bars. Pure function so tests can check every preset headlessly.
export function mediaBarMetrics(barSize, barEdge = 'top') {
    const size = Number.isFinite(barSize) && barSize > 0 ? Math.round(barSize) : 36;
    const vertical = barEdge === 'left' || barEdge === 'right';
    if (vertical) {
        const artPx = Math.min(32, Math.max(20, size - 10));
        return {
            size,
            vertical: true,
            stacked: false,
            artPx,
            gap: 4,
            waveWidth: 16,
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
    const artPx = Math.min(24, Math.max(18, size - 6));
    return {
        size,
        vertical: false,
        stacked: false,
        artPx,
        gap: 6,
        waveWidth: 16,
        waveHeight: 13,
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

function copyVariantDict(dict, target, replace) {
    if (replace) target.clear();
    if (!dict) return { propChanged: false, position: null };
    let propChanged = false;
    let position = null;
    const n = dict.n_children();
    for (let i = 0; i < n; i++) {
        const entry = dict.get_child_value(i);
        const key = entry.get_child_value(0).get_string()[0];
        const val = entry.get_child_value(1).get_variant();
        if (key === 'Position') {
            position = variantNumber(val);
            continue;
        }
        if (!PLAYER_PROP_KEYS.has(key)) continue;
        target.set(key, val);
        propChanged = true;
    }
    return { propChanged, position };
}

export function enable(ctx) {
    const { Gtk, GLib, Gio } = ctx;
    const hasFullGtk = Boolean(Gtk.Image && Gtk.DrawingArea && Gtk.Popover && ctx.Gdk);

    const removeTimeout = (id) => {
        if (!id) return;
        if (typeof ctx.timeoutRemove === 'function') ctx.timeoutRemove(id);
        else GLib.source_remove(id);
    };
    const nowUs = () => GLib.get_monotonic_time();

    const pinPath = GLib.build_filenamev([ctx.dataDir, 'pinned-player']);
    let pinned = null;
    let pinnedBus = null;
    try {
        const [ok, bytes] = GLib.file_get_contents(pinPath);
        if (ok) pinned = new TextDecoder().decode(bytes).trim() || null;
    } catch (e) { /* no pin */ }

    const savePin = (short, busName = null) => {
        pinned = short || null;
        pinnedBus = short ? (busName || null) : null;
        try {
            GLib.file_set_contents(pinPath, pinned || '');
        } catch (e) { /* non-fatal */ }
        render();
    };

    let disposed = false;
    const cancel = new Gio.Cancellable();
    const lifeCleanups = [];
    const openCbs = [];
    const closeCbs = [];
    let popover = null;
    let popoverStack = null;
    const popoverCards = new Map(); // busName -> card
    let popoverOrder = '';
    let popoverOpen = false;
    let tickId = 0;
    let listRetryId = 0;
    const players = new Map(); // busName -> handle
    const waiting = new Set(); // names past MAX_PLAYERS, oldest first
    let active = null; // busName currently shown on the bar
    let seq = 0;
    const life = {
        cancel,
        alive: () => !disposed,
        isOpen: () => popoverOpen,
        close: () => { popover?.popdown?.(); },
        onOpen: (fn) => openCbs.push(fn),
        onClose: (fn) => closeCbs.push(fn),
        onCleanup: (fn) => lifeCleanups.push(fn),
    };

    // Keep titleLabel as the first Gtk.Label constructed in enable() so headless
    // tests that inspect labels[0] read the track title cleanly.
    const root = new Gtk.Box({ visible: false });
    root.add_css_class('media-bar-root');
    const pill = new Gtk.Button({ has_frame: false });
    pill.add_css_class('flat');
    pill.add_css_class('media-bar-btn');
    root.append(pill);

    const titleLabel = new Gtk.Label({ label: '', single_line_mode: true, xalign: 0 });
    titleLabel.add_css_class('media-bar-title');
    titleLabel.set_ellipsize?.(3 /* Pango.EllipsizeMode.END */);
    titleLabel.set_max_width_chars(TITLE_MAX_CHARS);

    let metrics = mediaBarMetrics(ctx.barSize, ctx.barEdge);
    let content = null;
    let artFrame = null;
    let artImage = null;
    let textBox = null;
    let artistLabel = null;
    let wave = null;
    let art = null;
    let notSandboxed = null;
    const appInfoCache = new LruCache(DESKTOP_INFO_CACHE_ENTRIES);

    let reducedAnim = false;
    let waveTickId = 0;
    let waveStartUs = 0;
    let lastWaveFrameUs = 0;
    let activePlaying = false;

    const readReduced = () => {
        if (!hasFullGtk) return;
        try {
            if (Gtk.Settings?.get_default?.()?.gtk_enable_animations === false) {
                reducedAnim = true;
                return;
            }
        } catch (e) { /* headless */ }
        // One async Get with NO_AUTO_START: zero bus match rules.
        Gio.DBus.session.call(
            'org.workspacedesktop.Core',
            '/org/workspacedesktop/Core',
            PROPS_IFACE,
            'Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Core1', 'ReducedAnimations']),
            new GLib.VariantType('(v)'),
            Gio.DBusCallFlags.NO_AUTO_START,
            500,
            cancel,
            (c, res) => {
                let v = null;
                try {
                    v = c.call_finish(res).get_child_value(0).get_variant();
                } catch (e) { /* compositor absent in standalone tests */ }
                if (disposed) return;
                if (v?.get_type_string() === 'b' && v.get_boolean()) {
                    reducedAnim = true;
                    syncWaveAnim();
                    wave?.queue_draw();
                }
            }
        );
    };

    const stopWaveAnim = () => {
        if (waveTickId) {
            try { wave?.remove_tick_callback(waveTickId); } catch (e) { /* widget gone */ }
            waveTickId = 0;
        }
        lastWaveFrameUs = 0;
    };

    // Frame-clock driven (wl_surface.frame): when the compositor hides a bar
    // (for example reveal: overview or screen off), it stops issuing frame
    // callbacks so zero redraw work runs in the background.
    const syncWaveAnim = () => {
        if (!wave) return;
        const want = !disposed && activePlaying && !reducedAnim && root.get_visible() && wave.get_mapped();
        if (want && !waveTickId) {
            if (!waveStartUs) waveStartUs = nowUs();
            lastWaveFrameUs = 0;
            waveTickId = wave.add_tick_callback((_w, clock) => {
                if (disposed || !activePlaying || reducedAnim || !root.get_visible() || !wave.get_mapped()) {
                    waveTickId = 0;
                    lastWaveFrameUs = 0;
                    return GLib.SOURCE_REMOVE;
                }
                const frameUs = clock?.get_frame_time?.() || nowUs();
                if (!lastWaveFrameUs || frameUs - lastWaveFrameUs >= WAVE_FRAME_US) {
                    lastWaveFrameUs = frameUs;
                    wave.queue_draw();
                }
                return GLib.SOURCE_CONTINUE;
            });
        } else if (!want && waveTickId) {
            stopWaveAnim();
        }
    };

    const applyBarLayout = () => {
        metrics = mediaBarMetrics(ctx.barSize, ctx.barEdge);
        if (!hasFullGtk) return;
        for (const cls of SIZE_CLASSES) pill.remove_css_class(cls);
        pill.add_css_class(metrics.sizeClass);

        content.set_orientation(metrics.vertical ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL);
        content.set_spacing(metrics.gap);
        artFrame.set_size_request(metrics.artPx, metrics.artPx);
        artImage.set_size_request(metrics.artPx, metrics.artPx);
        textBox.set_visible(!metrics.vertical);
        titleLabel.set_max_width_chars(metrics.stacked ? TITLE_MAX_CHARS : COMPACT_MAX_CHARS);
        wave.set_size_request(metrics.waveWidth, metrics.waveHeight);
        popover?.set_position(positionAway(Gtk, ctx.barEdge));
    };

    if (hasFullGtk) {
        art = artLoader(ctx, life);
        notSandboxed = sandboxCheck(ctx, life, '/proc');

        content = new Gtk.Box({
            orientation: Gtk.Orientation.HORIZONTAL,
            spacing: metrics.gap,
            valign: Gtk.Align.CENTER,
            halign: Gtk.Align.CENTER,
        });
        artFrame = new Gtk.Box({
            overflow: Gtk.Overflow.HIDDEN,
            valign: Gtk.Align.CENTER,
            halign: Gtk.Align.CENTER,
            hexpand: false,
            vexpand: false,
        });
        artFrame.add_css_class('media-bar-art');
        artImage = new Gtk.Image({
            hexpand: false,
            vexpand: false,
            halign: Gtk.Align.CENTER,
            valign: Gtk.Align.CENTER,
        });
        artFrame.append(artImage);

        textBox = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 0,
            valign: Gtk.Align.CENTER,
            hexpand: false,
        });
        textBox.add_css_class('media-bar-text');
        artistLabel = new Gtk.Label({ label: '', single_line_mode: true, xalign: 0, visible: false });
        artistLabel.add_css_class('media-bar-artist');
        artistLabel.set_ellipsize(3 /* Pango.EllipsizeMode.END */);
        artistLabel.set_max_width_chars(TITLE_MAX_CHARS);
        textBox.append(titleLabel);
        textBox.append(artistLabel);

        wave = new Gtk.DrawingArea({
            valign: Gtk.Align.CENTER,
            halign: Gtk.Align.CENTER,
            hexpand: false,
            vexpand: false,
        });
        wave.add_css_class('media-bar-wave');
        wave.set_draw_func((area, cr, width, height) => {
            const phaseSec = waveStartUs ? (nowUs() - waveStartUs) / 1e6 : 0;
            const levels = waveformLevels(phaseSec, activePlaying, reducedAnim);
            const rgba = area.get_color();
            const alpha = rgba.alpha * (activePlaying ? 1.0 : 0.48);
            cr.setSourceRGBA(rgba.red, rgba.green, rgba.blue, alpha);
            const bw = metrics.barWidth;
            const gap = metrics.barGap;
            const totalW = WAVE_BAR_COUNT * bw + (WAVE_BAR_COUNT - 1) * gap;
            const startX = (width - totalW) / 2;
            const maxH = Math.min(height, metrics.waveHeight);
            const bottomY = (height + maxH) / 2;
            for (let i = 0; i < WAVE_BAR_COUNT; i++) {
                const bh = Math.max(bw, maxH * levels[i]);
                drawRoundedBar(cr, startX + i * (bw + gap), bottomY - bh, bw, bh);
            }
        });
        ctx.connect(wave, 'map', () => {
            syncWaveAnim();
            wave.queue_draw();
        });
        ctx.connect(wave, 'unmap', () => stopWaveAnim());

        content.append(artFrame);
        content.append(textBox);
        content.append(wave);
        pill.set_child(content);

        // Middle-click toggles Play/Pause on the active player without opening
        // the popover, respecting CanPlay and CanPause.
        if (Gtk.GestureClick) {
            const mid = new Gtk.GestureClick({ button: 2 });
            ctx.connect(mid, 'released', () => {
                const p = active ? players.get(active) : null;
                if (!p || !p.canControl) return;
                const playing = p.status === 'Playing';
                if (playing ? p.canPause : p.canPlay) p.call(playing ? 'Pause' : 'Play');
            });
            pill.add_controller(mid);
        }

        ctx.connect(pill, 'notify::scale-factor', () => {
            const p = active ? players.get(active) : null;
            if (p) loadBarArt(p);
        });
        if (typeof ctx.onBarChanged === 'function') {
            ctx.onBarChanged(() => {
                applyBarLayout();
                render();
                const p = active ? players.get(active) : null;
                if (p) loadBarArt(p);
            });
        }
        applyBarLayout();
        readReduced();
    }

    // --- bar album art state ----------------------------------------------------
    let barArtKey = null;
    let barShownArtKey = null;
    let barArtCancel = null;
    let barArtRetry = false;
    let barFallbackEntry = undefined;
    let barAppIcon = null;

    const dropUnusedArt = (...keys) => {
        if (!art) return;
        for (const key of keys) {
            if (!key) continue;
            let shared = key === barArtKey || key === barShownArtKey;
            if (!shared) {
                for (const c of popoverCards.values()) {
                    if (c.usesArt(key)) {
                        shared = true;
                        break;
                    }
                }
            }
            if (!shared) art.cache.delete(key);
        }
    };

    const showBarFallback = (p) => {
        if (!hasFullGtk) return;
        barShownArtKey = null;
        const accent = currentAccentName();
        const entryKey = p ? `${p.desktopEntry}|${playerBusId(p)}|${accent}` : '';
        if (entryKey !== barFallbackEntry) {
            barFallbackEntry = entryKey;
            const info = p ? playerAppInfo(ctx, p, appInfoCache) : null;
            barAppIcon = desktopAppIconWith(ctx.Gio, info, accent) ?? null;
        }
        const iconPx = Math.max(14, Math.round(metrics.artPx * (barAppIcon ? 0.72 : 0.56)));
        if (barAppIcon) artImage.set_from_gicon(barAppIcon);
        else artImage.set_from_icon_name('audio-x-generic-symbolic');
        artImage.set_pixel_size(iconPx);
        artFrame.add_css_class('fallback');
    };

    const showBarArt = (tex, key) => {
        if (!hasFullGtk) return;
        barShownArtKey = key;
        artImage.set_from_paintable(tex);
        artImage.set_pixel_size(metrics.artPx);
        artFrame.remove_css_class('fallback');
    };

    const clearBarArt = () => {
        if (!hasFullGtk) return;
        const keys = [barArtKey, barShownArtKey];
        art.drop(barArtCancel);
        barArtCancel = null;
        barArtRetry = false;
        barArtKey = null;
        barShownArtKey = null;
        artImage.clear();
        dropUnusedArt(...keys);
    };

    const loadBarArt = (p) => {
        if (!hasFullGtk || !p || !root.get_visible()) return;
        const sf = Math.min(4, Math.max(1, pill.get_scale_factor() || 1));
        const px = metrics.artPx;
        const url = mediaArtUrl(p);
        const key = url ? `${px}@${sf}|${url}` : '';
        if (key === barArtKey && !barArtRetry) {
            if (!key || (barShownArtKey !== key && artImage.get_storage_type() !== Gtk.ImageType.PAINTABLE)) {
                showBarFallback(p);
            } else if (barShownArtKey === key) {
                artImage.set_pixel_size(px);
            }
            return;
        }
        const oldArtKey = barArtKey;
        const oldShownKey = barShownArtKey;
        barArtCancel?.cancel();
        barArtCancel = null;
        barArtKey = key;
        barArtRetry = false;
        const cached = key ? art.cache.get(key) : null;
        if (cached) {
            showBarArt(cached, key);
            dropUnusedArt(oldArtKey, oldShownKey);
            return;
        }
        if (!key || cached === null) {
            showBarFallback(p);
            dropUnusedArt(oldArtKey, oldShownKey);
            return;
        }
        if (artImage.get_storage_type() !== Gtk.ImageType.PAINTABLE) showBarFallback(p);
        barArtCancel = art.load(url, px * sf, key, (tex) => {
            // Key completion on barArtKey rather than the requesting player so
            // a second player sharing the same URL receives the finished load
            // if the first player exits mid-fetch.
            if (disposed || barArtKey !== key || !active) return;
            barArtCancel = null;
            barArtRetry = !tex && art.cache.get(key) === undefined;
            if (tex) showBarArt(tex, key);
            else showBarFallback(players.get(active) ?? p);
            dropUnusedArt(oldArtKey, oldShownKey);
        });
    };

    // --- popover with full media cards -----------------------------------------
    const anyTicking = () => {
        for (const c of popoverCards.values()) if (c.ticking()) return true;
        return false;
    };

    const syncTick = () => {
        const want = !disposed && popoverOpen && anyTicking();
        if (want && !tickId) {
            tickId = ctx.timeoutAdd(1000, () => {
                try {
                    if (!disposed && popoverOpen && anyTicking()) {
                        for (const c of popoverCards.values()) if (c.ticking()) c.tick();
                        if (anyTicking()) return GLib.SOURCE_CONTINUE;
                    }
                } catch (e) {
                    ctx.logError(e, '[media] seek tick');
                }
                tickId = 0;
                return GLib.SOURCE_REMOVE;
            });
        } else if (!want && tickId) {
            removeTimeout(tickId);
            tickId = 0;
        }
    };

    // Match buildMediaCard eligibility once properties have been fetched (or all
    // retries are exhausted) so an empty or dead player never leaves a permanent
    // pill whose popover has no cards.
    const barEligible = (p) => p.ready && (playerHasContent(p) || (!p.fetched && !p.fetchExhausted));

    const resolvedPinnedBus = (list) => {
        const eligible = list.filter(barEligible);
        if (pinnedBus && eligible.some((p) => p.busName === pinnedBus)) return pinnedBus;
        if (!pinned) return null;
        const matching = eligible.filter((p) => playerBusId(p) === pinned);
        if (!matching.length) return null;
        const withContent = matching.filter(playerHasContent);
        return orderPlayers(withContent.length ? withContent : matching)[0]?.busName ?? null;
    };

    const orderWithPin = (list) => {
        const base = orderPlayers(list);
        const target = resolvedPinnedBus(base);
        if (!target) return base;
        const idx = base.findIndex((p) => p.busName === target);
        if (idx <= 0) return base;
        const [hit] = base.splice(idx, 1);
        base.unshift(hit);
        return base;
    };

    const togglePin = (p) => {
        if (disposed) return;
        const cur = resolvedPinnedBus([...players.values()]);
        if (cur === p.busName) savePin(null, null);
        else if (!p.gone && players.get(p.busName) === p) savePin(playerBusId(p), p.busName);
    };

    const orderForPopover = (list) => orderWithPin(list);

    const closePopoverState = () => {
        if (!popoverOpen) return;
        popoverOpen = false;
        for (const p of players.values()) unsubscribeSeeked(p);
        for (const c of popoverCards.values()) c.stopArt();
        syncTick();
        for (const fn of closeCbs) fn();
    };

    const addPopoverCard = (p) => {
        if (!popoverStack || popoverCards.has(p.busName)) return;
        const card = buildMediaCard(ctx, life, p, {
            art,
            appInfoCache,
            dropUnusedArt,
            logTag: '[media]',
            pinAction: {
                isPinned: () => resolvedPinnedBus([...players.values()]) === p.busName,
                visible: () => {
                    if (resolvedPinnedBus([...players.values()]) === p.busName) return true;
                    let shown = 0;
                    for (const pl of players.values()) if (pl.ready && playerHasContent(pl)) shown++;
                    return shown > 1;
                },
                toggle: () => togglePin(p),
            },
        });
        popoverCards.set(p.busName, card);
        popoverStack.append(card.widget);
    };

    const removePopoverCard = (busName) => {
        const c = popoverCards.get(busName);
        if (!c) return;
        popoverCards.delete(busName);
        c.dispose();
        popoverStack?.remove(c.widget);
        popoverOrder = '';
    };

    const syncPopover = () => {
        if (!popover || !popoverOpen) return false;
        for (const p of players.values()) {
            if (p.ready && !popoverCards.has(p.busName)) addPopoverCard(p);
        }
        const sorted = orderForPopover([...popoverCards.values()].map((c) => c.p));
        const key = sorted.map((p) => p.busName).join('\n');
        if (key !== popoverOrder) {
            let prev = null;
            for (const p of sorted) {
                const w = popoverCards.get(p.busName).widget;
                popoverStack.reorder_child_after(w, prev);
                prev = w;
            }
            popoverOrder = key;
        }
        let anyShown = false;
        for (const c of popoverCards.values()) {
            c.render();
            if (c.widget.get_visible()) {
                c.loadArt();
                anyShown = true;
            }
        }
        if (!anyShown) {
            if (popover.get_visible()) popover.popdown();
            closePopoverState();
            return false;
        }
        syncTick();
        return true;
    };

    const subscribeSeeked = (p) => {
        if (p.seekSub || p.gone || disposed) return;
        p.seekSub = Gio.DBus.session.signal_subscribe(
            p.busName, PLAYER_IFACE, 'Seeked', MPRIS_PATH, null, Gio.DBusSignalFlags.NONE,
            (_c, _s, _p, _i, _m, params) => {
                if (disposed || p.gone || params?.get_type_string() !== '(x)') return;
                const v = variantNumber(params.get_child_value(0));
                if (v === null) return;
                p.setPos(Math.max(0, v), true);
                if (popoverOpen) queueRender();
            }
        );
    };

    const clearRetry = (p) => {
        if (!p.retryId) return;
        const id = p.retryId;
        p.retryId = 0;
        removeTimeout(id);
    };

    const unsubscribeSeeked = (p) => {
        if (!p.seekSub) return;
        const id = p.seekSub;
        p.seekSub = 0;
        try { Gio.DBus.session.signal_unsubscribe(id); } catch (e) { /* bus gone */ }
    };

    const ensurePopover = () => {
        if (popover || !hasFullGtk) return popover;
        popover = barPopover(Gtk);
        popover.add_css_class('workspace-menu');
        popover.add_css_class('quick-settings');
        popover.add_css_class('media-bar-popover');
        popoverStack = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
        popoverStack.add_css_class('media-bar-popover-stack');
        const scroll = new Gtk.ScrolledWindow({
            hscrollbar_policy: Gtk.PolicyType.NEVER,
            propagate_natural_height: true,
            max_content_height: 400,
            child: popoverStack,
        });
        popover.set_child(scroll);
        popover.set_parent(pill);
        popover.set_position(positionAway(Gtk, ctx.barEdge));
        ctx.connect(popover, 'closed', closePopoverState);
        return popover;
    };

    const togglePopover = () => {
        if (!hasFullGtk || !active) return;
        ensurePopover();
        if (!popover) return;
        if (popover.get_visible()) {
            popover.popdown();
            return;
        }
        popover.set_position(positionAway(Gtk, ctx.barEdge));
        popoverOpen = true;
        for (const p of players.values()) {
            if (!p.ready) continue;
            subscribeSeeked(p);
            if (p.length > 0) p.refreshPosition();
        }
        for (const fn of openCbs) fn();
        if (syncPopover() && popoverOpen) popover.popup();
    };

    ctx.connect(pill, 'clicked', togglePopover);

    // --- MPRIS player tracking (explicit signal_subscribe, 0 proxy leaks) ------
    const timingChanged = (a, b) => a.status !== b.status || a.rate !== b.rate;
    const trackChanged = (a, b) => a.trackId !== b.trackId || a.title !== b.title;

    const displayNameOf = (p) => {
        if (hasFullGtk && p.desktopEntry !== p._cachedEntry) {
            p._cachedEntry = p.desktopEntry;
            const info = playerAppInfo(ctx, p, appInfoCache);
            p._desktopName = clampText(info?.get_display_name());
        }
        return p._desktopName || p.identity || playerBusId(p);
    };

    const pickActive = () => {
        const eligible = [...players.values()].filter(barEligible);
        if (!eligible.length) return null;
        return orderWithPin(eligible)[0]?.busName ?? null;
    };

    const render = () => {
        if (disposed) return;
        active = pickActive();
        if (!active) {
            activePlaying = false;
            stopWaveAnim();
            if (popoverOpen) {
                popover?.popdown();
                closePopoverState();
            }
            root.set_visible(false);
            clearBarArt();
            return;
        }
        const p = players.get(active);
        const appName = displayNameOf(p);
        const primary = p.title || appName;
        const secondary = p.artists || (p.title ? appName : '');
        const singleLine = [primary, p.artists].filter(Boolean).join(' · ');

        if (metrics.stacked || !hasFullGtk) {
            titleLabel.set_label(primary);
            if (artistLabel) {
                artistLabel.set_label(secondary);
                artistLabel.set_visible(!!secondary);
            }
        } else {
            titleLabel.set_label(singleLine || primary);
            artistLabel?.set_visible(false);
        }

        const wasPlaying = activePlaying;
        activePlaying = p.status === 'Playing';
        root.set_visible(true);

        if (hasFullGtk) {
            const stateWord = activePlaying ? 'Playing' : p.status === 'Stopped' ? 'Stopped' : 'Paused';
            const summary = secondary ? `${primary}, ${secondary}` : primary;
            pill.set_tooltip_text(`${summary} (${stateWord})`);
            pill.update_property?.([Gtk.AccessibleProperty.LABEL], [`${summary}, ${stateWord}. Media controls`]);
            loadBarArt(p);
            if (activePlaying && !wasPlaying) waveStartUs = nowUs();
            syncWaveAnim();
            wave?.queue_draw();
            if (popoverOpen) syncPopover();
        }
    };

    // Coalesce bursty PropertiesChanged floods so a noisy player costs at most
    // one render per RENDER_MS.
    let renderQueued = false;
    let renderTimer = 0;
    const queueRender = () => {
        if (renderQueued || disposed) return;
        renderQueued = true;
        renderTimer = ctx.timeoutAdd(RENDER_MS, () => {
            renderQueued = false;
            renderTimer = 0;
            render();
            return GLib.SOURCE_REMOVE;
        });
    };

    const applyProps = (p) => {
        const before = { status: p.status, rate: p.rate, trackId: p.trackId, title: p.title, length: p.length };
        const next = readPlayerPropsFromLookup(GLib, (k) => p.rawProps.get(k) ?? null);
        if (timingChanged(before, next)) p.setPos(p.position());
        Object.assign(p, next);
        if (trackChanged(before, next)) p.setPos(0, false);
        const reread = timingChanged(before, next) || trackChanged(before, next) || before.length !== next.length;
        if (reread && popoverOpen) p.refreshPosition();
    };

    const readRoot = (p) => {
        if (!hasFullGtk || disposed || p.gone || !p.owner) return;
        Gio.DBus.session.call(
            p.owner, MPRIS_PATH, PROPS_IFACE, 'GetAll', new GLib.Variant('(s)', [ROOT_IFACE]),
            new GLib.VariantType('(a{sv})'), Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, cancel,
            (c, res) => {
                let all = null;
                try {
                    all = c.call_finish(res).get_child_value(0);
                } catch (e) {
                    all = null;
                }
                if (disposed || p.gone || !all) return;
                const str = (k) => clampText(all.lookup_value(k, new GLib.VariantType('s'))?.get_string()[0]);
                p.rootReady = all.n_children() > 0;
                p.identity = str('Identity');
                p.desktopEntry = str('DesktopEntry');
                p.canRaise = all.lookup_value('CanRaise', new GLib.VariantType('b'))?.get_boolean() ?? false;
                if (p.ready) queueRender();
            }
        );
    };

    const initOwner = (p, owner) => {
        if (!hasFullGtk || disposed || p.gone || !owner || p.owner) return;
        p.owner = owner;
        readRoot(p);
        notSandboxed(owner).catch(() => false).then((yes) => {
            if (disposed || p.gone) return;
            p.webArt = yes === true;
            if (p.ready) queueRender();
        });
    };

    const resolveOwner = (p) => {
        if (!hasFullGtk || disposed || p.gone || p.owner) return;
        Gio.DBus.session.call(
            'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'GetNameOwner',
            new GLib.Variant('(s)', [p.busName]), new GLib.VariantType('(s)'),
            Gio.DBusCallFlags.NONE, MPRIS_CALL_MS, cancel,
            (c, res) => {
                let owner = null;
                try {
                    [owner] = c.call_finish(res).deep_unpack();
                } catch (e) { /* player left */ }
                if (disposed || p.gone || !owner) return;
                initOwner(p, owner);
            }
        );
    };

    const fetch = (name, p, attempt = 0) => {
        clearRetry(p);
        const gen = ++p.gen;
        Gio.DBus.session.call(
            name, MPRIS_PATH, PROPS_IFACE, 'GetAll',
            new GLib.Variant('(s)', [PLAYER_IFACE]), new GLib.VariantType('(a{sv})'),
            Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, cancel,
            (c, res) => {
                let props = null;
                try {
                    props = c.call_finish(res).get_child_value(0);
                } catch (e) {
                    props = null;
                }
                if (disposed || players.get(name) !== p || gen < p.applied) return;
                const usableProps = Boolean(props && (props.n_children() > 0 || p.fetched));
                if (usableProps) {
                    p.applied = gen;
                    if (gen === p.gen) clearRetry(p);
                    p.fetched = true;
                    p.fetchExhausted = false;
                    copyVariantDict(props, p.rawProps, true);
                    applyProps(p);
                    if (!p.rootReady && p.owner) readRoot(p);
                    if (popoverOpen && p.length > 0 && !p.posKnown) p.refreshPosition();
                } else {
                    if (gen !== p.gen) return;
                    p.applied = gen;
                    clearRetry(p);
                    if (attempt < FETCH_RETRY_MS.length) {
                        p.fetchExhausted = false;
                        p.retryId = ctx.timeoutAdd(FETCH_RETRY_MS[attempt], () => {
                            p.retryId = 0;
                            if (!disposed && players.get(name) === p && gen === p.gen) fetch(name, p, attempt + 1);
                            return GLib.SOURCE_REMOVE;
                        });
                    } else {
                        p.fetchExhausted = true;
                    }
                }
                if (!p.ready) {
                    p.ready = true;
                    if (popoverOpen) subscribeSeeked(p);
                    render();
                } else {
                    queueRender();
                }
            }
        );
    };

    const promoteWaiting = () => {
        for (const n of waiting) {
            if (players.size >= MAX_PLAYERS) break;
            waiting.delete(n);
            addPlayer(n, null);
        }
    };

    const removePlayer = (name) => {
        waiting.delete(name);
        if (pinnedBus === name) pinnedBus = null;
        const p = players.get(name);
        if (!p) return;
        p.gone = true;
        clearRetry(p);
        players.delete(name);
        try { Gio.DBus.session.signal_unsubscribe(p.sub); } catch (e) { /* bus gone */ }
        unsubscribeSeeked(p);
        removePopoverCard(name);
        if (p.ready) render();
        promoteWaiting();
    };

    const addPlayer = (name, owner = null) => {
        if (disposed || players.has(name)) return;
        if (players.size >= MAX_PLAYERS) {
            if (waiting.size < MAX_WAITING) waiting.add(name);
            return;
        }
        const p = {
            busName: name,
            owner: null,
            seq: ++seq,
            gone: false,
            sub: 0,
            seekSub: 0,
            rawProps: new Map(),
            ready: false,
            fetched: false,
            fetchExhausted: false,
            retryId: 0,
            gen: 0,
            applied: 0,
            identity: '',
            desktopEntry: '',
            canRaise: false,
            rootReady: false,
            webArt: null,
            _cachedEntry: undefined,
            _desktopName: '',
            ...readPlayerPropsFromLookup(GLib, () => null),
            pos: 0,
            at: nowUs(),
            posKnown: false,
            posGen: 0,
            posBusy: false,
            posAgain: false,
        };
        p.setPos = (us, known = p.posKnown) => {
            p.pos = us;
            p.at = nowUs();
            p.posKnown = known;
            p.posGen++;
        };
        p.position = (t = nowUs()) => extrapolatePosition(
            { pos: p.pos, at: p.at, rate: p.rate, playing: p.status === 'Playing', length: p.length },
            t
        );
        p.refreshPosition = () => {
            if (disposed || p.gone) return;
            if (p.posBusy) {
                p.posAgain = true;
                return;
            }
            p.posBusy = true;
            const gen = p.posGen;
            Gio.DBus.session.call(
                name, MPRIS_PATH, PROPS_IFACE, 'Get', new GLib.Variant('(ss)', [PLAYER_IFACE, 'Position']),
                new GLib.VariantType('(v)'), Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, cancel,
                (c, res) => {
                    let v = null;
                    try {
                        v = variantNumber(c.call_finish(res).get_child_value(0).get_variant());
                    } catch (e) {
                        v = null;
                    }
                    if (disposed || p.gone) return;
                    p.posBusy = false;
                    if (v !== null && p.posGen === gen) {
                        p.setPos(Math.max(0, v), true);
                        if (popoverOpen) queueRender();
                    }
                    if (p.posAgain) {
                        p.posAgain = false;
                        p.refreshPosition();
                    }
                }
            );
        };
        p.call = (method, params = null, onError = null) => {
            if (disposed || p.gone) return;
            Gio.DBus.session.call(
                name, MPRIS_PATH, PLAYER_IFACE, method, params, null,
                Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, cancel,
                (c, res) => {
                    let failed = false;
                    try {
                        c.call_finish(res);
                    } catch (e) {
                        failed = true;
                    }
                    if (disposed || !failed || !onError) return;
                    try { onError(); } catch (err) { ctx.logError(err, `media: ${method}`); }
                }
            );
        };
        p.seekTo = (us) => {
            if (disposed || p.gone || !p.canSeek || !(p.length > 0) || !p.trackId || !Number.isFinite(us)) return;
            const target = Math.round(Math.min(Math.max(0, us), p.length));
            p.setPos(target, true);
            const gen = p.posGen;
            p.call('SetPosition', new GLib.Variant('(ox)', [p.trackId, target]), () => {
                if (!p.gone && p.posGen === gen) p.refreshPosition();
            });
        };
        p.raise = () => {
            if (disposed || p.gone || !p.canRaise || !p.owner) return;
            Gio.DBus.session.call(
                p.owner, MPRIS_PATH, ROOT_IFACE, 'Raise', null, null,
                Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, cancel,
                (c, res) => {
                    try { c.call_finish(res); } catch (e) { /* player gone */ }
                }
            );
        };
        p.activate = async () => {
            if (disposed || p.gone || !p.owner) return;
            try {
                if (await focusPlayerWindow(ctx, life, p, p.owner)) return;
            } catch (e) { /* compositor may be absent */ }
            if (!disposed && !p.gone) p.raise();
        };

        // Subscribed before the first fetch so no change between them is lost.
        p.sub = Gio.DBus.session.signal_subscribe(
            name, PROPS_IFACE, 'PropertiesChanged', MPRIS_PATH, PLAYER_IFACE,
            Gio.DBusSignalFlags.NONE,
            (_c, _s, _p, _i, _m, params) => {
                if (disposed || players.get(name) !== p || params?.get_type_string() !== '(sa{sv}as)') return;
                try {
                    const changed = params.get_child_value(1);
                    const gone = params.get_child_value(2).get_strv();
                    const { propChanged, position } = copyVariantDict(changed, p.rawProps, false);
                    if (propChanged) applyProps(p);
                    if (position !== null) p.setPos(Math.max(0, position), true);
                    if (gone.some((k) => PLAYER_PROP_KEYS.has(k))) {
                        fetch(name, p);
                        return;
                    }
                    if (p.ready && (propChanged || (position !== null && popoverOpen))) queueRender();
                } catch (e) {
                    ctx.logError(e, 'media: PropertiesChanged handler threw');
                }
            }
        );
        players.set(name, p);
        fetch(name, p);
        if (owner) initOwner(p, owner);
        else resolveOwner(p);
    };

    const watchId = Gio.DBus.session.signal_subscribe(
        'org.freedesktop.DBus', 'org.freedesktop.DBus', 'NameOwnerChanged',
        '/org/freedesktop/DBus', MPRIS_NS, Gio.DBusSignalFlags.MATCH_ARG0_NAMESPACE,
        (_c, _s, _p, _i, _m, params) => {
            if (disposed) return;
            try {
                const [name, oldOwner, newOwner] = params.deep_unpack();
                if (!name.startsWith(MPRIS_PREFIX)) return;
                if (oldOwner) removePlayer(name);
                if (newOwner) addPlayer(name, newOwner);
            } catch (e) {
                ctx.logError(e, 'media: NameOwnerChanged handler threw');
            }
        }
    );

    const stopAccent = onAccentChange(() => {
        if (disposed || !hasFullGtk || !root.get_visible() || barShownArtKey) return;
        const p = active ? players.get(active) : null;
        if (p) showBarFallback(p);
    });

    ctx.onCleanup(() => {
        stopAccent();
        disposed = true;
        popoverOpen = false;
        pinnedBus = null;
        cancel.cancel();
        stopWaveAnim();
        if (listRetryId) removeTimeout(listRetryId);
        listRetryId = 0;
        if (renderTimer) removeTimeout(renderTimer);
        renderTimer = 0;
        if (tickId) removeTimeout(tickId);
        tickId = 0;
        try { Gio.DBus.session.signal_unsubscribe(watchId); } catch (e) { /* bus gone */ }
        for (const p of players.values()) {
            p.gone = true;
            clearRetry(p);
            try { Gio.DBus.session.signal_unsubscribe(p.sub); } catch (e) { /* bus gone */ }
            unsubscribeSeeked(p);
        }
        players.clear();
        waiting.clear();
        for (const c of popoverCards.values()) c.dispose();
        popoverCards.clear();
        clearBarArt();
        if (popover) {
            try { popover.popdown(); } catch (e) { /* already closed */ }
            try { popover.unparent(); } catch (e) { /* already detached */ }
            popover = null;
            popoverStack = null;
        }
        for (const fn of lifeCleanups) {
            try { fn(); } catch (e) { /* best effort */ }
        }
        lifeCleanups.length = 0;
        appInfoCache.clear();
    });

    const listPlayers = (attempt = 0) => Gio.DBus.session.call(
        'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames',
        null, new GLib.VariantType('(as)'), Gio.DBusCallFlags.NONE, -1, cancel,
        (c, res) => {
            let names = null;
            try {
                [names] = c.call_finish(res).deep_unpack();
            } catch (e) {
                names = null;
            }
            if (disposed) return;
            if (!names) {
                if (attempt < FETCH_RETRY_MS.length) {
                    if (listRetryId) removeTimeout(listRetryId);
                    listRetryId = ctx.timeoutAdd(FETCH_RETRY_MS[attempt], () => {
                        listRetryId = 0;
                        if (!disposed) listPlayers(attempt + 1);
                        return GLib.SOURCE_REMOVE;
                    });
                }
                return;
            }
            for (const n of names) {
                if (typeof n === 'string' && n.startsWith(MPRIS_PREFIX)) addPlayer(n, null);
            }
        }
    );
    listPlayers();

    return {
        widget: root,
        contextMenu: () => {
            const entries = [];
            const p = active ? players.get(active) : null;
            if (p && p.canControl) {
                const playing = p.status === 'Playing';
                if (playing ? p.canPause : p.canPlay) {
                    entries.push({
                        id: `${playing ? 'pause' : 'play'}:${p.busName}:${p.seq}`,
                        label: playing ? 'Pause' : 'Play',
                        activate: () => p.call(playing ? 'Pause' : 'Play'),
                    });
                }
                if (p.canGoPrevious) {
                    entries.push({
                        id: `previous:${p.busName}:${p.seq}`,
                        label: 'Previous track',
                        activate: () => p.call('Previous'),
                    });
                }
                if (p.canGoNext) {
                    entries.push({
                        id: `next:${p.busName}:${p.seq}`,
                        label: 'Next track',
                        activate: () => p.call('Next'),
                    });
                }
            }
            const eligible = orderWithPin([...players.values()].filter(barEligible));
            const pinnedTarget = resolvedPinnedBus(eligible);
            const nameCounts = new Map();
            const baseNames = eligible.map((pl) => {
                const base = displayNameOf(pl) || playerBusId(pl);
                nameCounts.set(base, (nameCounts.get(base) || 0) + 1);
                return base;
            });
            const labelCounts = new Map();
            for (let i = 0; i < eligible.length; i++) {
                const pl = eligible[i];
                const base = baseNames[i];
                let labelName = base;
                if (nameCounts.get(base) > 1) {
                    const rawSuffix = clampText(pl.title) || pl.busName.slice(MPRIS_PREFIX.length);
                    const suffix = rawSuffix.length > MENU_SUFFIX_MAX
                        ? `${rawSuffix.slice(0, MENU_SUFFIX_MAX - 1)}…`
                        : rawSuffix;
                    labelName = `${base} · ${suffix}`;
                }
                const seen = (labelCounts.get(labelName) || 0) + 1;
                labelCounts.set(labelName, seen);
                if (seen > 1) labelName = `${labelName} (${seen})`;
                const isPinned = pl.busName === pinnedTarget;
                entries.push({
                    id: `${isPinned ? 'unpin' : 'pin'}:${pl.busName}:${pl.seq}`,
                    label: isPinned ? `Unpin ${labelName}` : `Pin ${labelName}`,
                    activate: () => togglePin(pl),
                });
            }
            return entries.length ? entries : [{ id: 'empty', label: 'No media players running', activate: () => {} }];
        },
    };
}

export function disable() {}
