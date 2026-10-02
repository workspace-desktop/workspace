// Media — MPRIS2 now-playing for the bar (the plasmusic-toolbar / GNOME Media
// Controls pattern): watches every org.mpris.MediaPlayer2.* name, shows the
// active player's title — artist with ⏮ ⏯ ⏭, hides entirely when no player is
// around, and lets the user PIN a preferred player (persisted) so the widget
// stops flip-flopping between a music app and a browser tab.

const MPRIS_PREFIX = 'org.mpris.MediaPlayer2.';
const PLAYER_IFACE = 'org.mpris.MediaPlayer2.Player';
const MPRIS_PATH = '/org/mpris/MediaPlayer2';
const MAX_CHARS = 40;
const RENDER_MS = 100;

export function enable(ctx) {
    const { Gtk, GLib, Gio } = ctx;

    const pinPath = GLib.build_filenamev([ctx.dataDir, 'pinned-player']);
    let pinned = null;
    try {
        const [ok, bytes] = GLib.file_get_contents(pinPath);
        if (ok) pinned = new TextDecoder().decode(bytes).trim() || null;
    } catch (e) { /* no pin */ }

    const box = new Gtk.Box({ spacing: 4, visible: false });
    const prev = new Gtk.Button({ icon_name: 'media-skip-backward-symbolic' });
    const playPause = new Gtk.Button({ icon_name: 'media-playback-start-symbolic' });
    const next = new Gtk.Button({ icon_name: 'media-skip-forward-symbolic' });
    for (const b of [prev, playPause, next]) b.add_css_class('flat');
    const label = new Gtk.Label({ label: '', single_line_mode: true });
    label.set_ellipsize?.(3 /* Pango END */);
    label.set_max_width_chars(MAX_CHARS);
    box.append(prev);
    box.append(playPause);
    box.append(next);
    box.append(label);

    // busName -> DBusProxy for its Player interface. The proxy fetches the
    // properties once and then follows the player's PropertiesChanged signals,
    // so nothing here polls.
    const players = new Map();
    const pending = new Set(); // names whose proxy is still being built
    let active = null; // busName currently displayed
    // Teardown gate: async D-Bus callbacks landing after dispose must not
    // touch disposed widgets or connect handlers nobody will disconnect.
    let disposed = false;
    const cancel = new Gio.Cancellable();

    const call = (name, method) => {
        Gio.DBus.session.call(name, MPRIS_PATH, PLAYER_IFACE, method, null, null,
            Gio.DBusCallFlags.NONE, -1, null, (c, res) => {
                try { c.call_finish(res); } catch (e) { /* player gone */ }
            });
    };
    ctx.connect(prev, 'clicked', () => active && call(active, 'Previous'));
    ctx.connect(playPause, 'clicked', () => active && call(active, 'PlayPause'));
    ctx.connect(next, 'clicked', () => active && call(active, 'Next'));

    // MPRIS properties come from any session app. A player can publish
    // xesam:title as a number or Metadata as the wrong type, so every read is
    // type-checked and falls back to an empty string.
    const str = (v) => (typeof v === 'string' ? v : '');
    const info = (proxy) => {
        try {
            const statusV = proxy.get_cached_property('PlaybackStatus');
            const status = statusV?.is_of_type(new GLib.VariantType('s')) ? statusV.get_string()[0] : 'Stopped';
            const metaV = proxy.get_cached_property('Metadata');
            const meta = metaV?.is_of_type(new GLib.VariantType('a{sv}')) ? metaV.deep_unpack() : {};
            const title = str(meta['xesam:title']?.deep_unpack?.());
            const artists = meta['xesam:artist']?.deep_unpack?.();
            const artist = Array.isArray(artists) ? artists.map(str).filter(Boolean).join(', ') : str(artists);
            return { status, title, artist };
        } catch (e) {
            return { status: 'Stopped', title: '', artist: '' };
        }
    };

    const render = () => {
        if (disposed) return;
        // Pick: the pinned player if alive, else any Playing, else any player.
        const names = [...players.keys()];
        const infos = new Map(names.map((n) => [n, info(players.get(n).proxy)]));
        active =
            (pinned && names.find((n) => {
                const id = n.slice(MPRIS_PREFIX.length).replace(/\.instance[-_]?\d+$/, '');
                return id === pinned;
            })) ||
            names.find((n) => infos.get(n).status === 'Playing') ||
            names[0] || null;
        if (!active) {
            box.set_visible(false);
            return;
        }
        const p = infos.get(active);
        const text = [p.title, p.artist].filter(Boolean).join(' · ');
        label.set_label(text || active.slice(MPRIS_PREFIX.length));
        playPause.set_icon_name(p.status === 'Playing'
            ? 'media-playback-pause-symbolic'
            : 'media-playback-start-symbolic');
        box.set_visible(true);
    };

    // A player may send PropertiesChanged as often as it likes (some send Position
    // many times a second, against the spec). Changes within RENDER_MS share one
    // render, so a chatty player costs at most one redraw per RENDER_MS.
    let renderQueued = false;
    const queueRender = () => {
        if (renderQueued || disposed) return;
        renderQueued = true;
        ctx.timeoutAdd(RENDER_MS, () => {
            renderQueued = false;
            render();
            return GLib.SOURCE_REMOVE;
        });
    };

    const removePlayer = (name) => {
        pending.delete(name);
        const p = players.get(name);
        if (!p) return;
        try { p.proxy.disconnect(p.hid); } catch (e) { /* already gone */ }
        players.delete(name);
        render();
    };

    const addPlayer = (name) => {
        if (disposed || players.has(name) || pending.has(name)) return;
        pending.add(name);
        // GET_INVALIDATED_PROPERTIES: a player that only invalidates Metadata
        // (instead of sending the new value) still gets re-read.
        const flags = Gio.DBusProxyFlags.DO_NOT_AUTO_START
            | (Gio.DBusProxyFlags.GET_INVALIDATED_PROPERTIES ?? 0);
        Gio.DBusProxy.new_for_bus(Gio.BusType.SESSION, flags, null, name, MPRIS_PATH, PLAYER_IFACE,
            cancel, (_o, res) => {
                if (disposed || !pending.has(name)) return; // gone while we waited
                pending.delete(name);
                let proxy;
                try {
                    proxy = Gio.DBusProxy.new_for_bus_finish(res);
                } catch (e) {
                    return;
                }
                // Connected directly, not with ctx.connect: a player leaving must drop
                // its handler at once, or the proxy and its match rule stay until reload.
                const hid = proxy.connect('g-properties-changed', () => queueRender());
                players.set(name, { proxy, hid });
                render();
            });
    };

    // Players coming and going. arg0 namespace match: the bus sends us only the
    // MPRIS names (no trailing dot on the namespace, or nothing matches).
    const watchId = Gio.DBus.session.signal_subscribe('org.freedesktop.DBus', 'org.freedesktop.DBus',
        'NameOwnerChanged', '/org/freedesktop/DBus', 'org.mpris.MediaPlayer2',
        Gio.DBusSignalFlags.MATCH_ARG0_NAMESPACE, (_c, _s, _p, _i, _m, params) => {
            if (disposed) return;
            try {
                const [name, oldOwner, newOwner] = params.deep_unpack();
                if (!name.startsWith(MPRIS_PREFIX)) return;
                if (oldOwner) removePlayer(name); // a new owner is a new player: rebuild
                if (newOwner) addPlayer(name);
            } catch (e) {
                ctx.logError(e, 'media: NameOwnerChanged handler threw');
            }
        });
    ctx.onCleanup(() => {
        disposed = true;
        cancel.cancel();
        Gio.DBus.session.signal_unsubscribe(watchId);
        for (const p of players.values()) {
            try { p.proxy.disconnect(p.hid); } catch (e) { /* already gone */ }
        }
        players.clear();
        pending.clear();
    });

    // The players already running when the bar starts. Once, not on a timer:
    // NameOwnerChanged reports every later one.
    Gio.DBus.session.call('org.freedesktop.DBus', '/org/freedesktop/DBus',
        'org.freedesktop.DBus', 'ListNames', null, new GLib.VariantType('(as)'),
        Gio.DBusCallFlags.NONE, -1, cancel, (c, res) => {
            if (disposed) return;
            try {
                const [names] = c.call_finish(res).deep_unpack();
                for (const n of names) {
                    if (n.startsWith(MPRIS_PREFIX)) addPlayer(n);
                }
            } catch (e) { /* bus hiccup: NameOwnerChanged still adds new players */ }
        });

    return {
        widget: box,
        contextMenu: () => {
            const entries = [...players.keys()].map((name) => {
                // Full identity minus the prefix and any per-launch instance
                // suffix — truncating at the first dot would collapse every
                // reverse-DNS player (io.bassi.Amberol → "io").
                const short = name.slice(MPRIS_PREFIX.length).replace(/\.instance[-_]?\d+$/, '');
                const isPinned = pinned === short;
                return {
                    label: isPinned ? `Unpin ${short}` : `Pin ${short}`,
                    activate: () => {
                        // Re-read at activation: `pinned` may have changed since
                        // the menu was built (label refreshes on next open).
                        pinned = pinned === short ? null : short;
                        try {
                            GLib.file_set_contents(pinPath, pinned || '');
                        } catch (e) { /* non-fatal */ }
                        render();
                    },
                };
            });
            return entries.length ? entries : [{ label: 'No media players running', activate: () => {} }];
        },
    };
}

export function disable() {}
