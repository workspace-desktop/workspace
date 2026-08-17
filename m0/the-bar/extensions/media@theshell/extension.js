// Media — MPRIS2 now-playing for the bar (the plasmusic-toolbar / GNOME Media
// Controls pattern): watches every org.mpris.MediaPlayer2.* name, shows the
// active player's title — artist with ⏮ ⏯ ⏭, hides entirely when no player is
// around, and lets the user PIN a preferred player (persisted) so the widget
// stops flip-flopping between a music app and a browser tab.

const MPRIS_PREFIX = 'org.mpris.MediaPlayer2.';
const PLAYER_IFACE = 'org.mpris.MediaPlayer2.Player';
const MPRIS_PATH = '/org/mpris/MediaPlayer2';
const MAX_CHARS = 40;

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

    const players = new Map(); // busName -> { status, title, artist }
    let active = null; // busName currently displayed
    // Teardown gate: async D-Bus callbacks landing after dispose must not
    // touch disposed widgets or re-arm bus watches that nobody will unwatch.
    let disposed = false;

    const call = (name, method) => {
        Gio.DBus.session.call(name, MPRIS_PATH, PLAYER_IFACE, method, null, null,
            Gio.DBusCallFlags.NONE, -1, null, (c, res) => {
                try { c.call_finish(res); } catch (e) { /* player gone */ }
            });
    };
    ctx.connect(prev, 'clicked', () => active && call(active, 'Previous'));
    ctx.connect(playPause, 'clicked', () => active && call(active, 'PlayPause'));
    ctx.connect(next, 'clicked', () => active && call(active, 'Next'));

    const render = () => {
        // Pick: the pinned player if alive, else any Playing, else any player.
        const names = [...players.keys()];
        active =
            (pinned && names.find((n) => {
                const id = n.slice(MPRIS_PREFIX.length).replace(/\.instance[-_]?\d+$/, '');
                return id === pinned;
            })) ||
            names.find((n) => players.get(n).status === 'Playing') ||
            names[0] || null;
        if (!active) {
            box.set_visible(false);
            return;
        }
        const p = players.get(active);
        const text = [p.title, p.artist].filter(Boolean).join(' — ');
        label.set_label(text || active.slice(MPRIS_PREFIX.length));
        playPause.set_icon_name(p.status === 'Playing'
            ? 'media-playback-pause-symbolic'
            : 'media-playback-start-symbolic');
        box.set_visible(true);
    };

    const refreshPlayer = (name) => {
        Gio.DBus.session.call(name, MPRIS_PATH, 'org.freedesktop.DBus.Properties', 'GetAll',
            new GLib.Variant('(s)', [PLAYER_IFACE]), null,
            Gio.DBusCallFlags.NONE, -1, null, (c, res) => {
                if (disposed) return;
                try {
                    const [props] = c.call_finish(res).deep_unpack();
                    const meta = props.Metadata?.deep_unpack?.() || {};
                    const artists = meta['xesam:artist']?.deep_unpack?.();
                    players.set(name, {
                        status: props.PlaybackStatus?.deep_unpack?.() || 'Stopped',
                        title: meta['xesam:title']?.deep_unpack?.() || '',
                        artist: Array.isArray(artists) ? artists.join(', ') : '',
                    });
                } catch (e) {
                    players.delete(name);
                }
                render();
            });
    };

    // Track MPRIS names coming and going.
    const watchIds = new Map();
    const watchName = (name) => {
        if (disposed || watchIds.has(name)) return;
        const id = Gio.bus_watch_name(Gio.BusType.SESSION, name,
            Gio.BusNameWatcherFlags.NONE,
            () => refreshPlayer(name),
            () => {
                // A departed player's watch must go too: browsers mint a NEW
                // instance-suffixed name per launch, so keeping dead watches
                // accumulates for the whole bar session.
                players.delete(name);
                const dead = watchIds.get(name);
                if (dead !== undefined) {
                    Gio.bus_unwatch_name(dead);
                    watchIds.delete(name);
                }
                render();
            });
        watchIds.set(name, id);
    };
    ctx.onCleanup(() => {
        disposed = true;
        for (const id of watchIds.values()) Gio.bus_unwatch_name(id);
        watchIds.clear();
    });

    const scanNames = () => {
        Gio.DBus.session.call('org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'ListNames', null, null,
            Gio.DBusCallFlags.NONE, -1, null, (c, res) => {
                if (disposed) return;
                try {
                    const [names] = c.call_finish(res).deep_unpack();
                    for (const n of names) {
                        if (n.startsWith(MPRIS_PREFIX)) watchName(n);
                    }
                } catch (e) { /* bus hiccup: next scan */ }
            });
    };
    scanNames();
    ctx.timeoutAddSeconds(5, () => {
        scanNames();
        for (const name of players.keys()) refreshPlayer(name); // track position/status
        return GLib.SOURCE_CONTINUE;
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
