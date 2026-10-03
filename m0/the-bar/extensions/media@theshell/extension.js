// Media — MPRIS2 now-playing for the bar (the plasmusic-toolbar / GNOME Media
// Controls pattern): watches every org.mpris.MediaPlayer2.* name, shows the
// active player's title — artist with ⏮ ⏯ ⏭, hides entirely when no player is
// around, and lets the user PIN a preferred player (persisted) so the widget
// stops flip-flopping between a music app and a browser tab.

const MPRIS_PREFIX = 'org.mpris.MediaPlayer2.';
const PLAYER_IFACE = 'org.mpris.MediaPlayer2.Player';
const PROPS_IFACE = 'org.freedesktop.DBus.Properties';
const MPRIS_PATH = '/org/mpris/MediaPlayer2';
const MAX_CHARS = 40;
const RENDER_MS = 100;
const FETCH_RETRY_MS = [1000, 2000, 4000, 8000];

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

    // busName -> { sub, status, meta, ready, ... } for its Player interface. The
    // properties are fetched once and then follow the player's PropertiesChanged
    // signal, so nothing here polls. This is what a Gio.DBusProxy would do, but its
    // bus match rules live until the proxy is garbage collected, and a browser
    // registers a new name per launch. A plain subscription is dropped on the spot
    // when the player leaves. `ready` turns true once the first fetch answered.
    const players = new Map();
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
    const info = (p) => {
        try {
            const statusV = p.status;
            const status = statusV?.is_of_type(new GLib.VariantType('s')) ? statusV.get_string()[0] : 'Stopped';
            const metaV = p.meta;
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
        const names = [...players.keys()].filter((n) => players.get(n).ready);
        const infos = new Map(names.map((n) => [n, info(players.get(n))]));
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
        const p = players.get(name);
        if (!p) return;
        players.delete(name);
        try { Gio.DBus.session.signal_unsubscribe(p.sub); } catch (e) { /* bus gone */ }
        if (p.ready) render();
    };

    // Read PlaybackStatus and Metadata of player `p` (again). An answer older than
    // one already applied, or one for a player that left, is dropped. Older answers
    // are not dropped just for being older, so a player that invalidates faster
    // than it answers still gets shown.
    // A failed read (a timeout, or the object not exported yet) is tried again
    // after 1, 2, 4 and 8 s; meanwhile the player shows as stopped.
    const fetch = (name, p, attempt = 0) => {
        const gen = ++p.gen;
        Gio.DBus.session.call(name, MPRIS_PATH, PROPS_IFACE, 'GetAll',
            new GLib.Variant('(s)', [PLAYER_IFACE]), new GLib.VariantType('(a{sv})'),
            Gio.DBusCallFlags.NO_AUTO_START, 5000, cancel, (c, res) => {
                let props = null;
                try {
                    props = c.call_finish(res).get_child_value(0);
                } catch (e) {
                    props = null;
                }
                if (disposed || players.get(name) !== p || gen < p.applied) return;
                p.applied = gen;
                if (props) {
                    p.status = props.lookup_value('PlaybackStatus', null);
                    p.meta = props.lookup_value('Metadata', null);
                } else if (attempt < FETCH_RETRY_MS.length) {
                    ctx.timeoutAdd(FETCH_RETRY_MS[attempt], () => {
                        // Only if no newer read started and the player is still here.
                        if (!disposed && players.get(name) === p && gen === p.gen) fetch(name, p, attempt + 1);
                        return GLib.SOURCE_REMOVE;
                    });
                }
                if (!p.ready) {
                    p.ready = true;
                    render();
                } else {
                    queueRender();
                }
            });
    };

    const addPlayer = (name) => {
        if (disposed || players.has(name)) return;
        const p = { sub: 0, status: null, meta: null, ready: false, gen: 0, applied: 0 };
        // Subscribed before the first fetch, so no change between the two is lost.
        p.sub = Gio.DBus.session.signal_subscribe(name, PROPS_IFACE, 'PropertiesChanged', MPRIS_PATH,
            PLAYER_IFACE, Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _m, params) => {
                if (disposed || players.get(name) !== p) return;
                try {
                    const changed = params.get_child_value(1);
                    const status = changed.lookup_value('PlaybackStatus', null);
                    const meta = changed.lookup_value('Metadata', null);
                    if (status) p.status = status;
                    if (meta) p.meta = meta;
                    // A player may only invalidate a property instead of sending its
                    // new value, so read both again.
                    const gone = params.get_child_value(2).get_strv();
                    if (gone.includes('PlaybackStatus') || gone.includes('Metadata')) {
                        fetch(name, p);
                        return;
                    }
                    if (p.ready && (status || meta)) queueRender();
                } catch (e) {
                    ctx.logError(e, 'media: PropertiesChanged handler threw');
                }
            });
        players.set(name, p);
        fetch(name, p);
    };

    // Players coming and going. With the arg0 namespace match the bus sends us only
    // the MPRIS names (no trailing dot on the namespace, or nothing matches).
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
            try { Gio.DBus.session.signal_unsubscribe(p.sub); } catch (e) { /* bus gone */ }
        }
        players.clear();
    });

    // The players already running when the bar starts. Once, not on a timer, since
    // NameOwnerChanged reports every later one. A failed read is tried again after
    // the FETCH_RETRY_MS delays, because no signal will report a player that is
    // already up.
    const listPlayers = (attempt = 0) => Gio.DBus.session.call('org.freedesktop.DBus',
        '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames', null,
        new GLib.VariantType('(as)'), Gio.DBusCallFlags.NONE, -1, cancel, (c, res) => {
            let names = null;
            try {
                [names] = c.call_finish(res).deep_unpack();
            } catch (e) {
                names = null;
            }
            if (disposed) return;
            if (!names) {
                if (attempt < FETCH_RETRY_MS.length) {
                    ctx.timeoutAdd(FETCH_RETRY_MS[attempt], () => {
                        if (!disposed) listPlayers(attempt + 1);
                        return GLib.SOURCE_REMOVE;
                    });
                }
                return;
            }
            for (const n of names) {
                if (typeof n === 'string' && n.startsWith(MPRIS_PREFIX)) addPlayer(n);
            }
        });
    listPlayers();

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
