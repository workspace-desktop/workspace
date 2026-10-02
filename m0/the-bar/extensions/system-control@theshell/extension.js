// System Control — a GNOME-quick-settings-style panel in one bar button.
//
// enable() returns a single Gtk.MenuButton whose popover holds a set of SECTIONS:
// header (settings placeholder + shutdown), brightness (internal via logind/sysfs +
// external monitors via ddcutil), volume (PipeWire/pactl), network (NetworkManager),
// and media (MPRIS players). Every section is OPTIONAL and self-probing: it starts
// hidden and reveals itself only once its subsystem answers, so a machine without
// e.g. a backlight, ddcutil, PipeWire, NetworkManager, or any media player simply
// shows fewer rows — never a dead control and never a blank panel.
//
// Reliability: nothing blocks the GTK main loop — every external call is async
// (Gio.Subprocess.communicate_utf8_async / Gio.DBus async / *_async file I/O). A
// per-instance `life` (a disposed flag + a shared Gio.Cancellable, both armed at
// enable() time) gates every deferred callback, so an async probe that resolves AFTER
// a hot-reload does nothing and acquires nothing — no orphaned pactl-subscribe child,
// no post-dispose widget mutation. Churny per-player MPRIS handlers are connected
// directly and disconnected when the player leaves. A throwing section builder is
// caught and dropped so one broken subsystem can't blank the panel.

const PANEL_WIDTH = 360;

// --- small async helpers --------------------------------------------------------

// A probe that has not answered in this long is hung (nmcli waiting on a wedged
// NetworkManager, bluetoothctl on a dead adapter): killed, so the next tick's
// spawn does not stack another one behind it.
const PROBE_TIMEOUT_MS = 5000;

// The polled status probes go through here (see spawn's `probe`).
const probeSpawn = (ctx, life, argv, onDone) => spawn(ctx, life, argv, onDone, { probe: true });

// Spawn argv, capture stdout, call back (ok, stdout). Never throws to the caller, never
// blocks. `life` gates the completion (a cancelled/disposed instance is a no-op) and its
// Cancellable aborts the in-flight op on reload. Returns the Subprocess (or null).
//
// `{ probe: true }` is for the polled status commands, and ONLY those: the 10 s poll
// spawned every probe on every tick whether or not the previous one had returned,
// so a hung nmcli accumulated a child per tick; and a reload cancelled the read but
// never the child. A probe that is still running is not spawned again — the new
// caller's callback is queued on the running one, so its generation still gets
// the answer — a probe past PROBE_TIMEOUT_MS is killed, and a reload kills every
// probe still running. A user action (`nmcli connection up`, `bluetoothctl
// connect`, `ddcutil setvcp`) legitimately takes longer than that and is never
// coalesced or killed.
function spawn(ctx, life, argv, onDone, { probe = false } = {}) {
    if (!life.inflight) {
        life.inflight = new Map(); // command line -> { proc, callbacks }
        life.onCleanup(() => {
            for (const { proc } of life.inflight.values()) {
                try { proc.force_exit(); } catch (e) { /* already gone */ }
            }
            life.inflight.clear();
        });
    }
    const key = probe ? argv.join('\0') : null;
    if (key !== null && life.inflight.has(key)) {
        // Still running: share its result rather than start another.
        if (onDone) life.inflight.get(key).callbacks.push(onDone);
        return life.inflight.get(key).proc;
    }
    let proc;
    try {
        proc = ctx.Gio.Subprocess.new(
            argv,
            ctx.Gio.SubprocessFlags.STDOUT_PIPE | ctx.Gio.SubprocessFlags.STDERR_SILENCE
        );
    } catch (e) {
        if (onDone && life.alive()) onDone(false, '');
        return null;
    }
    const entry = { proc, callbacks: onDone ? [onDone] : [] };
    if (key !== null) {
        life.inflight.set(key, entry);
        ctx.timeoutAdd(PROBE_TIMEOUT_MS, () => {
            if (life.inflight.get(key) === entry) {
                try { proc.force_exit(); } catch (e) { /* already gone */ }
                // Free the slot here as well: the next tick must be able to probe
                // again even if the read of the killed child never completes.
                life.inflight.delete(key);
            }
            return ctx.GLib.SOURCE_REMOVE;
        });
    }
    proc.communicate_utf8_async(null, life.cancel, (p, res) => {
        if (key !== null && life.inflight.get(key) === entry) life.inflight.delete(key);
        if (!life.alive()) return;
        let ok = false;
        let out = '';
        try {
            [, out] = p.communicate_utf8_finish(res);
            ok = p.get_exit_status() === 0;
        } catch (e) {
            ok = false;
        }
        for (const cb of entry.callbacks) cb(ok, out || '');
    });
    return proc;
}

// Is `exe` on PATH? (gates optional CLI backends like ddcutil.) `exe` is passed as a POSITIONAL
// arg ($1), never interpolated into the script, so it can't inject a shell even if a future
// caller passes a config-derived name. `command -v` is a POSIX builtin (needs a shell).
function hasExe(ctx, life, exe, cb) {
    spawn(ctx, life, ['sh', '-c', 'command -v "$1" >/dev/null 2>&1', 'sh', exe], (ok) => cb(ok));
}

// Every mode string Workspaces1.SetLayout accepts that tiles something, as the
// core's LayoutKind::from_mode spells them (m0/the-core/src/layout/mod.rs). The
// Tiling pill sends `layout.tilingMode` from config.json, and a hand-edited value
// outside this list would only get an InvalidArgs error back, so it falls back to
// 'mixed' instead.
export const TILING_MODES = [
    'tiled', 'bsp', 'mixed', 'mixed-bsp', 'mixed-rows', 'mixed-row', 'rows', 'row',
    'monocle', 'stack', 'spiral', 'dwindle', 'smeary', 'smeary-horizontal',
    'smeary-vertical', 'rio',
];

// The mode the Tiling pill turns on: config's `layout.tilingMode` when the core
// accepts it, else 'mixed' (the Settings default).
export function tilingModeFrom(configured) {
    if (typeof configured !== 'string') return 'mixed';
    const m = configured.toLowerCase();
    return TILING_MODES.includes(m) ? m : 'mixed';
}

// A trailing debounce backed by a RAW GLib timer: kept OUT of the host's tracked-timeout
// Set (which isn't pruned on one-shot completion, so routing self-removing timers through
// ctx.timeoutAdd would leave stale ids + GLib-CRITICAL noise at dispose). Frees a pending
// timer on reload and no-ops once disposed.
function debouncer(ctx, life, delay) {
    let id = 0;
    life.onCleanup(() => {
        if (id) {
            ctx.GLib.source_remove(id);
            id = 0;
        }
    });
    return (fn) => {
        if (id) ctx.GLib.source_remove(id);
        id = ctx.GLib.timeout_add(ctx.GLib.PRIORITY_DEFAULT, delay, () => {
            id = 0;
            if (life.alive()) {
                try {
                    fn();
                } catch (e) {
                    ctx.logError(e, 'debounced action threw');
                }
            }
            return ctx.GLib.SOURCE_REMOVE;
        });
    };
}

function sliderRow(ctx, iconName) {
    const { Gtk } = ctx;
    const row = new Gtk.Box({ spacing: 8 });
    const icon = new Gtk.Image({ icon_name: iconName });
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, 100, 1);
    scale.set_hexpand(true);
    scale.set_draw_value(false);
    row.append(icon);
    row.append(scale);
    return { row, scale, icon };
}

function sectionHeading(ctx, text) {
    const l = new ctx.Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('dim-label');
    return l;
}

function section(ctx) {
    return new ctx.Gtk.Box({ orientation: ctx.Gtk.Orientation.VERTICAL, spacing: 6, visible: false });
}

// --- header: title + settings placeholder + shutdown ----------------------------

function buildHeader(ctx, life) {
    const { Gtk } = ctx;
    const row = new Gtk.Box({ spacing: 6 });
    const title = new Gtk.Label({ label: 'System', xalign: 0, hexpand: true });
    title.add_css_class('heading');
    row.append(title);

    // Settings — opens the-settings (unique GApplication: a plain spawn shows or
    // raises the resident instance). The wrapper script resolves via THESHELL_ROOT
    // (the supervisor exports it) with an in-tree fallback.
    const settingsBtn = new Gtk.Button({ icon_name: 'emblem-system-symbolic', has_frame: false });
    settingsBtn.add_css_class('qs-round');
    settingsBtn.set_tooltip_text('Settings');
    settingsBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Settings']);
    settingsBtn.connect('clicked', () => {
        const { Gio, GLib } = ctx;
        life.close(); // out of the way of the window it opens
        try {
            const root = GLib.getenv('THESHELL_ROOT');
            const selfDir = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
            const script = root
                ? GLib.build_filenamev([root, 'the-settings', 'run-settings.sh'])
                : GLib.build_filenamev([selfDir, '..', '..', '..', 'the-settings', 'run-settings.sh']);
            const launcher = Gio.SubprocessLauncher.new(Gio.SubprocessFlags.NONE);
            const env = GLib.get_environ().filter((v) => !v.startsWith('CORE_WAYLAND_DISPLAY='));
            env.push(`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`);
            launcher.set_environ(env);
            launcher.spawnv(['setsid', script]);
        } catch (err) {
            ctx.logError(err, '[system-control] could not launch Settings');
        }
    });
    row.append(settingsBtn);

    const shot = new Gtk.Button({ icon_name: 'camera-photo-symbolic', has_frame: false });
    shot.add_css_class('qs-round');
    shot.set_tooltip_text('Screenshot');
    shot.update_property([Gtk.AccessibleProperty.LABEL], ['Screenshot']);
    shot.connect('clicked', () => {
        // Close FIRST and wait for the unmap: the tool freezes the frame at open,
        // and a still-fading popover would be in the frozen shot (user report).
        life.closeThen(() => fireShot(ctx));
    });
    const fireShot = (ctx) => {
        // Ask the Core to open the-shot — the Core must spawn it so it inherits the
        // private control fd captures flow over. Spawning run-shot.sh ourselves would
        // give the-shot no control channel (and no way to capture).
        ctx.Gio.DBus.session.call(
            'org.theshell.Core',
            '/org/theshell/Core',
            'org.theshell.Core1',
            'OpenScreenshotUI',
            null,
            null,
            ctx.Gio.DBusCallFlags.NONE,
            -1,
            null,
            (conn, res) => {
                try {
                    conn.call_finish(res);
                } catch (err) {
                    ctx.logError(err, 'system-control: could not open the screenshot UI');
                }
            }
        );
    };
    row.append(shot);


    // Power menu — Exit Workspace (Core1.Quit) plus real power actions through logind
    // (Suspend / Reboot / Power Off). Destructive entries confirm on the FULL-SCREEN
    // secure system modal (Core1.Confirm → the-prompt, un-spoofable + input-isolated),
    // never an inline popover. Suspend needs no confirm (it's fully recoverable).
    const power = new Gtk.Button({ icon_name: 'system-shutdown-symbolic', has_frame: false });
    power.add_css_class('qs-round');
    power.set_tooltip_text('Power');
    power.update_property([Gtk.AccessibleProperty.LABEL], ['Power']);
    const menu = new Gtk.Popover();
    menu.add_css_class('theshell-menu');
    menu.set_parent(power);
    const mbox = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 8,
        margin_top: 10,
        margin_bottom: 10,
        margin_start: 10,
        margin_end: 10,
    });
    {
        // GNOME's submenu header: a circular icon badge + a bold title.
        const head = new Gtk.Box({ spacing: 12 });
        head.add_css_class('qs-power-head');
        const badge = new Gtk.Image({ icon_name: 'system-shutdown-symbolic', pixel_size: 16 });
        badge.add_css_class('qs-power-badge');
        head.append(badge);
        const title = new Gtk.Label({ label: 'Power Off', xalign: 0 });
        title.add_css_class('qs-power-title');
        head.append(title);
        mbox.append(head);
    }

    const run = (action) => {
        if (action === 'exit') {
            try {
                // ctx.core is the org.theshell.Core1 proxy; Quit stops the compositor, which the
                // supervisor treats as "end the session" (exit code 42), not a crash to respawn.
                ctx.core.QuitRemote((_r, err) => {
                    // The Core exits the instant it processes Quit, so the method reply can race the
                    // socket close — an expected "connection closed" here means shutdown SUCCEEDED,
                    // not a failure. Only log something unexpected.
                    if (err && !isClosedError(ctx, err)) ctx.logError(err, 'Core1.Quit failed');
                });
            } catch (e) {
                ctx.logError(e, 'Core1.Quit threw');
            }
        } else {
            // logind Suspend/Reboot/PowerOff: (b interactive) — true lets polkit decide;
            // our session's polkit agent answers any prompt on the secure modal.
            ctx.Gio.DBus.system.call(
                'org.freedesktop.login1',
                '/org/freedesktop/login1',
                'org.freedesktop.login1.Manager',
                action,
                new ctx.GLib.Variant('(b)', [true]),
                null,
                ctx.Gio.DBusCallFlags.NONE,
                -1,
                null,
                (conn, res) => {
                    try {
                        conn.call_finish(res);
                    } catch (err) {
                        ctx.logError(err, `system-control: logind ${action} failed`);
                    }
                }
            );
        }
    };

    const addAction = (label, action, destructive, body) => {
        const btn = new Gtk.Button({ label });
        btn.add_css_class('flat');
        btn.add_css_class('qs-power-row');
        btn.get_child().set_halign(Gtk.Align.START);
        ctx.connect(btn, 'clicked', () => {
            menu.popdown();
            if (!destructive) {
                run(action);
                return;
            }
            // Confirm on the secure modal. The call blocks until the user decides; an
            // error or anything but 'confirm' means do nothing (fail closed).
            try {
                ctx.core.ConfirmRemote(label, body, (decision, err) => {
                    if (err) {
                        if (!isClosedError(ctx, err))
                            ctx.logError(err, `system-control: Confirm(${label}) failed`);
                        return;
                    }
                    const choice = Array.isArray(decision) ? decision[0] : decision;
                    if (choice === 'confirm') run(action);
                });
            } catch (e) {
                ctx.logError(e, `system-control: Confirm(${label}) threw`);
            }
        });
        mbox.append(btn);
    };
    addAction('Suspend', 'Suspend', false, '');
    addAction('Restart…', 'Reboot', true, 'Restart the computer.');
    addAction('Power Off…', 'PowerOff', true, 'Shut the computer down.');
    mbox.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL }));
    addAction('Log Out…', 'exit', true, 'Log out of the Workspace session and return to the login screen.');

    menu.set_child(mbox);
    ctx.connect(power, 'clicked', () => menu.popup());
    life.onCleanup(() => menu.unparent());
    row.append(power);

    return row; // always visible
}

// A D-Bus/IO "the peer went away" error — expected when the Core exits mid-reply, so it means
// shutdown SUCCEEDED. NOT NO_REPLY: that only fires after the 25s call timeout, i.e. the Core got
// Quit but hung — a real failure we must still surface, not swallow.
function isClosedError(ctx, err) {
    try {
        return (
            err instanceof ctx.GLib.Error &&
            (err.matches(ctx.Gio.IOErrorEnum, ctx.Gio.IOErrorEnum.CLOSED) ||
                err.matches(ctx.Gio.DBusError, ctx.Gio.DBusError.DISCONNECTED))
        );
    } catch (e) {
        return false;
    }
}

// --- volume: PipeWire via pactl -------------------------------------------------

function buildVolume(ctx, life) {
    const { Gtk, GLib } = ctx;
    const SINK = '@DEFAULT_SINK@';
    const SOURCE = '@DEFAULT_SOURCE@';
    const box = section(ctx);
    box.append(sectionHeading(ctx, 'Volume'));

    // One `wpctl status` section → [{id, name, isDefault}] (same parse as the
    // settings Sound page: any OTHER section header terminates ours).
    const parseDevices = (stdout, sectionName) => {
        const devices = [];
        let inside = false;
        for (const line of String(stdout).split('\n')) {
            const header = line.match(/^ [├└]─ (\w+):/);
            if (header) {
                inside = header[1] === sectionName.replace(':', '');
                continue;
            }
            if (!inside) continue;
            const m = line.match(/^ [│ ]\s+(\*)?\s*(\d+)\.\s+(.+?)\s*\[vol:/);
            if (m) devices.push({ id: m[2], name: m[3].trim(), isDefault: !!m[1] });
        }
        return devices;
    };

    // A volume ROW with a chevron flyout listing that direction's devices —
    // GNOME's QS anatomy: slider for level, chevron to move the default.
    const audioRow = (iconName, mutedIcon, dir) => {
        const { row, scale, icon } = sliderRow(ctx, iconName);
        const chev = new Gtk.ToggleButton({ icon_name: 'go-next-symbolic' });
        chev.add_css_class('qs-flat-chev'); // plain arrow on the popover background —
        // the split-pill half-capsule belongs to the toggle grid, not sliders.
        row.append(chev);
        const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const rev = new Gtk.Revealer({
            transition_type: Gtk.RevealerTransitionType.SLIDE_DOWN,
            transition_duration: 160,
        });
        const pad = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        pad.add_css_class('qs-sub');
        pad.append(list);
        rev.set_child(pad);
        ctx.connect(chev, 'toggled', () => {
            rev.set_reveal_child(chev.get_active());
            chev.set_icon_name(chev.get_active() ? 'pan-down-symbolic' : 'go-next-symbolic');
            if (chev.get_active()) refreshDevices();
        });

        const wpSection = dir === 'sink' ? 'Sinks' : 'Sources';
        const refreshDevices = () => spawn(ctx, life, ['wpctl', 'status'], (ok, out) => {
            if (!ok || !life.alive()) return;
            const devices = parseDevices(out, wpSection);
            for (let c = list.get_first_child(); c; c = list.get_first_child()) list.remove(c);
            for (const d of devices) {
                const b = new Gtk.Button();
                b.add_css_class('flat');
                b.add_css_class('qs-sub-row');
                const hb = new Gtk.Box({ spacing: 8 });
                hb.append(new Gtk.Label({ label: d.name, xalign: 0, hexpand: true, ellipsize: 3, max_width_chars: 28 }));
                if (d.isDefault) hb.append(new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14 }));
                b.set_child(hb);
                ctx.connect(b, 'clicked', () => {
                    spawn(ctx, life, ['wpctl', 'set-default', d.id], () => refreshDevices());
                });
                list.append(b);
            }
        });

        const getV = dir === 'sink' ? 'get-sink-volume' : 'get-source-volume';
        const setV = dir === 'sink' ? 'set-sink-volume' : 'set-source-volume';
        const getM = dir === 'sink' ? 'get-sink-mute' : 'get-source-mute';
        const target = dir === 'sink' ? SINK : SOURCE;
        let uiUpdating = false;
        const write = debouncer(ctx, life, 60);
        const refresh = () => {
            spawn(ctx, life, ['pactl', getV, target], (ok, out) => {
                if (ok) {
                    const m = out.match(/(\d+)%/); // integer % is locale-safe (dB uses a comma)
                    if (m) {
                        uiUpdating = true;
                        scale.set_value(Math.min(100, parseInt(m[1], 10)));
                        uiUpdating = false;
                    }
                    row.set_visible(true);
                } else if (dir === 'source') {
                    row.set_visible(false); // no microphone at all → no dead slider
                    rev.set_reveal_child(false);
                    rev.set_visible(false); // a lingering open flyout would orphan (bot)
                }
                spawn(ctx, life, ['pactl', getM, target], (ok2, out2) => {
                    if (ok2) {
                        const muted = /:\s*yes/i.test(out2);
                        scale.set_opacity(muted ? 0.5 : 1.0);
                        icon.set_from_icon_name(muted ? mutedIcon : iconName);
                    }
                });
            });
        };
        ctx.connect(scale, 'value-changed', () => {
            if (uiUpdating) return;
            const v = Math.round(scale.get_value());
            write(() => spawn(ctx, life, ['pactl', setV, target, `${v}%`], null));
        });
        return { row, rev, refresh, refreshDevices };
    };

    const out = audioRow('audio-volume-high-symbolic', 'audio-volume-muted-symbolic', 'sink');
    const mic = audioRow('audio-input-microphone-symbolic', 'microphone-sensitivity-muted-symbolic', 'source');
    box.append(out.row);
    box.append(out.rev);
    box.append(mic.row);
    box.append(mic.rev);

    const refresh = () => {
        out.refresh();
        mic.refresh();
    };
    life.onOpen(refresh);
    life.onOpen(() => {
        out.refreshDevices();
        mic.refreshDevices();
    });

    // Availability: `pactl info` succeeds only when PulseAudio/pipewire-pulse is reachable.
    spawn(ctx, life, ['pactl', 'info'], (ok) => {
        if (!ok || !life.alive()) {
            ctx.log('audio unavailable (pactl); hiding volume');
            return;
        }
        box.set_visible(true);
        refresh();

        // Long-running `pactl subscribe` → debounced refresh on external changes. Only reached
        // when life is still alive (spawn's callback is gated), so it never spawns post-dispose.
        let sub;
        try {
            sub = ctx.Gio.Subprocess.new(
                ['pactl', 'subscribe'],
                ctx.Gio.SubprocessFlags.STDOUT_PIPE | ctx.Gio.SubprocessFlags.STDERR_SILENCE
            );
        } catch (e) {
            return;
        }
        life.onCleanup(() => {
            try {
                sub.force_exit();
            } catch (e) {}
        });
        const stdout = new ctx.Gio.DataInputStream({ base_stream: sub.get_stdout_pipe() });
        const bounce = debouncer(ctx, life, 150);
        const loop = () =>
            stdout.read_line_async(GLib.PRIORITY_DEFAULT, life.cancel, (s, res) => {
                if (!life.alive()) return;
                let line;
                try {
                    [line] = s.read_line_finish_utf8(res);
                } catch (e) {
                    return; // cancelled on reload
                }
                if (line === null) return; // pipe closed / server gone
                if (/ on (sink|source) | on server /.test(line)) bounce(refresh);
                loop();
            });
        loop();
    });

    return box;
}

// --- brightness: internal (logind/sysfs) + external monitors (ddcutil) ----------

function buildBrightness(ctx, life) {
    const { Gio, GLib } = ctx;
    const box = section(ctx);
    box.append(sectionHeading(ctx, 'Brightness'));

    const readNum = (path, cb) => {
        Gio.File.new_for_path(path).load_contents_async(life.cancel, (f, res) => {
            if (!life.alive()) return;
            try {
                const [ok, bytes] = f.load_contents_finish(res);
                cb(ok ? parseInt(new TextDecoder().decode(bytes).trim(), 10) : NaN);
            } catch (e) {
                cb(NaN);
            }
        });
    };

    // INTERNAL backlight: async-enumerate /sys/class/backlight (never block the loop), then
    // read actual/max async and write via logind SetBrightness (systemd is always present).
    const setupInternal = (dev) => {
        const base = `/sys/class/backlight/${dev}`;
        readNum(`${base}/max_brightness`, (max) => {
            if (!life.alive() || !Number.isFinite(max) || max <= 0) return;
            const { row, scale } = sliderRow(ctx, 'display-brightness-symbolic');
            let uiUpdating = false;
            const write = debouncer(ctx, life, 60);
            const refresh = () =>
                readNum(`${base}/actual_brightness`, (cur) => {
                    if (!Number.isFinite(cur)) return;
                    uiUpdating = true;
                    scale.set_value(Math.round((cur / max) * 100));
                    uiUpdating = false;
                });
            ctx.connect(scale, 'value-changed', () => {
                if (uiUpdating) return;
                const raw = Math.max(1, Math.round((scale.get_value() / 100) * max));
                write(() =>
                    Gio.DBus.system.call(
                        'org.freedesktop.login1',
                        '/org/freedesktop/login1/session/self',
                        'org.freedesktop.login1.Session',
                        'SetBrightness',
                        new GLib.Variant('(ssu)', ['backlight', dev, raw]),
                        null,
                        Gio.DBusCallFlags.NONE,
                        -1,
                        life.cancel,
                        (c, res) => {
                            if (!life.alive()) return;
                            try {
                                c.call_finish(res);
                            } catch (e) {
                                // A denied/failed write (e.g. a nested session that can't touch the
                                // real backlight) — snap the slider back to the hardware value.
                                ctx.logError(e, 'logind SetBrightness');
                                refresh();
                            }
                        }
                    )
                );
            });
            box.append(row);
            box.set_visible(true);
            life.onOpen(refresh); // pick up Fn-key / auto-dim changes when the panel opens
            refresh();
        });
    };

    try {
        Gio.File.new_for_path('/sys/class/backlight').enumerate_children_async(
            'standard::name',
            Gio.FileQueryInfoFlags.NONE,
            GLib.PRIORITY_DEFAULT,
            life.cancel,
            (d, res) => {
                if (!life.alive()) return;
                let en;
                try {
                    en = d.enumerate_children_finish(res);
                } catch (e) {
                    return; // no sysfs backlight
                }
                en.next_files_async(1, GLib.PRIORITY_DEFAULT, life.cancel, (e2, r2) => {
                    if (!life.alive()) return;
                    let infos = [];
                    try {
                        infos = e2.next_files_finish(r2);
                    } catch (e) {}
                    try {
                        e2.close_async(GLib.PRIORITY_DEFAULT, null, null);
                    } catch (e) {}
                    if (infos.length) setupInternal(infos[0].get_name());
                });
            }
        );
    } catch (e) {
        // no /sys/class/backlight — internal brightness simply doesn't appear
    }

    // EXTERNAL monitors via ddcutil (DDC/CI). Slow (i2c) so every call is async + writes are
    // debounced longer. One slider per detected display; the whole external part is absent when
    // ddcutil isn't installed or finds nothing (so a desktop without DDC shows no external row).
    hasExe(ctx, life, 'ddcutil', (has) => {
        if (!has || !life.alive()) return;
        spawn(ctx, life, ['ddcutil', 'detect', '--brief'], (ok, out) => {
            if (!ok || !life.alive()) return;
            const displays = [];
            for (const m of out.matchAll(/^Display\s+(\d+)/gm)) displays.push(parseInt(m[1], 10));
            for (const d of displays) {
                const { row, scale } = sliderRow(ctx, 'video-display-symbolic');
                let uiUpdating = false;
                const write = debouncer(ctx, life, 250); // a DDC write is hundreds of ms of i2c
                ctx.connect(scale, 'value-changed', () => {
                    if (uiUpdating) return;
                    const v = Math.round(scale.get_value());
                    write(() => spawn(ctx, life, ['ddcutil', 'setvcp', '10', String(v), '--display', String(d)], null));
                });
                box.append(row);
                box.set_visible(true);
                // Read VCP feature 10 (luminance) — slow (i2c), so async + best-effort. Re-read when
                // the panel opens so an external change (another DDC tool, the monitor's OSD) shows.
                const refresh = () =>
                    spawn(ctx, life, ['ddcutil', 'getvcp', '10', '--brief', '--display', String(d)], (rok, rout) => {
                        const m = rok && rout.match(/VCP\s+10\s+\S+\s+(\d+)\s+(\d+)/); // "VCP 10 C <cur> <max>"
                        if (m) {
                            const mx = parseInt(m[2], 10) || 100;
                            uiUpdating = true;
                            scale.set_value(Math.round((parseInt(m[1], 10) / mx) * 100));
                            uiUpdating = false;
                        }
                    });
                life.onOpen(refresh);
                refresh();
            }
        });
    });

    return box;
}

// --- media: MPRIS2 players ------------------------------------------------------

const MPRIS_PREFIX = 'org.mpris.MediaPlayer2.';
const MPRIS_NS = 'org.mpris.MediaPlayer2'; // arg0 namespace match (NO trailing dot)
const MPRIS_PATH = '/org/mpris/MediaPlayer2';
const PLAYER_IFACE = 'org.mpris.MediaPlayer2.Player';

function buildMedia(ctx, life) {
    const { Gio, GLib } = ctx;
    const box = section(ctx);
    box.append(sectionHeading(ctx, 'Media'));
    const stack = new ctx.Gtk.Box({ orientation: ctx.Gtk.Orientation.VERTICAL, spacing: 8 });
    box.append(stack);

    const cards = new Map(); // busName -> { widget, disconnectAll }
    const relayout = () => box.set_visible(cards.size > 0);

    const buildCard = (busName, proxy) => {
        const card = new ctx.Gtk.Box({ orientation: ctx.Gtk.Orientation.VERTICAL, spacing: 4 });
        card.add_css_class('card');
        const title = new ctx.Gtk.Label({ label: '', xalign: 0, hexpand: true, single_line_mode: true, max_width_chars: 30 });
        title.add_css_class('heading');
        const subtitle = new ctx.Gtk.Label({ label: '', xalign: 0, single_line_mode: true, max_width_chars: 30 });
        subtitle.add_css_class('dim-label');
        card.append(title);
        card.append(subtitle);
        const controls = new ctx.Gtk.Box({ spacing: 6, halign: ctx.Gtk.Align.CENTER });

        // Per-player handlers are connected DIRECTLY (not via ctx.connect) + tracked locally,
        // so a player leaving disconnects them immediately — ctx.connect would pin the proxy in
        // the host's handler list until reload, leaking a proxy + D-Bus match rule per churn.
        const hids = []; // [{obj, id}]
        const wire = (obj, sig, cb) => hids.push({ obj, id: obj.connect(sig, cb) });

        const mk = (iconName, method) => {
            const b = new ctx.Gtk.Button({ icon_name: iconName, has_frame: false });
            wire(b, 'clicked', () => {
                try {
                    proxy.call(method, null, Gio.DBusCallFlags.NONE, -1, life.cancel, (p, res) => {
                        if (!life.alive()) return;
                        try {
                            p.call_finish(res);
                        } catch (e) {
                            ctx.logError(e, `MPRIS ${method}`);
                        }
                    });
                } catch (e) {
                    ctx.logError(e, `MPRIS ${method}`);
                }
            });
            return b;
        };
        const prev = mk('media-skip-backward-symbolic', 'Previous');
        const playpause = mk('media-playback-start-symbolic', 'PlayPause');
        const next = mk('media-skip-forward-symbolic', 'Next');
        controls.append(prev);
        controls.append(playpause);
        controls.append(next);
        card.append(controls);

        // MPRIS metadata comes from arbitrary session apps: a malicious/buggy player
        // can publish xesam:title as an int, which would throw out of set_label. Coerce
        // every value to a string, and contain the whole render — this runs from a raw
        // (unguarded) g-properties-changed handler, so an escaped throw would land in
        // the GTK main loop.
        const str = (v) => (typeof v === 'string' ? v : '');
        const render = () => {
            try {
                const meta = proxy.get_cached_property('Metadata')?.deepUnpack() || {};
                const t = meta['xesam:title'] ? str(meta['xesam:title'].deepUnpack()) : '';
                const artists = meta['xesam:artist'] ? meta['xesam:artist'].deepUnpack() : [];
                title.set_label(t || busName.slice(MPRIS_PREFIX.length));
                subtitle.set_label(
                    Array.isArray(artists) ? artists.map(str).filter(Boolean).join(', ') : str(artists)
                );
                const status = proxy.get_cached_property('PlaybackStatus')?.get_string()?.[0];
                playpause.set_icon_name(status === 'Playing' ? 'media-playback-pause-symbolic' : 'media-playback-start-symbolic');
                prev.set_sensitive(proxy.get_cached_property('CanGoPrevious')?.get_boolean() ?? true);
                next.set_sensitive(proxy.get_cached_property('CanGoNext')?.get_boolean() ?? true);
            } catch (e) {
                ctx.logError(e, '[system-control] MPRIS render failed');
            }
        };
        wire(proxy, 'g-properties-changed', () => render());
        render();
        return {
            widget: card,
            disconnectAll: () => {
                for (const { obj, id } of hids) {
                    try {
                        obj.disconnect(id);
                    } catch (e) {}
                }
                hids.length = 0;
            },
        };
    };

    const addPlayer = (busName) => {
        if (cards.has(busName)) return;
        Gio.DBusProxy.new_for_bus(Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null, busName, MPRIS_PATH, PLAYER_IFACE, life.cancel, (o, res) => {
            if (!life.alive() || cards.has(busName)) return;
            let proxy;
            try {
                proxy = Gio.DBusProxy.new_for_bus_finish(res);
            } catch (e) {
                return;
            }
            const card = buildCard(busName, proxy);
            cards.set(busName, card);
            stack.append(card.widget);
            relayout();
        });
    };

    const removePlayer = (busName) => {
        const card = cards.get(busName);
        if (!card) return;
        card.disconnectAll();
        stack.remove(card.widget);
        cards.delete(busName);
        relayout();
    };

    // Discover current players, then track players coming/going via NameOwnerChanged.
    Gio.DBus.session.call(
        'org.freedesktop.DBus',
        '/org/freedesktop/DBus',
        'org.freedesktop.DBus',
        'ListNames',
        null,
        new GLib.VariantType('(as)'),
        Gio.DBusCallFlags.NONE,
        -1,
        life.cancel,
        (c, res) => {
            if (!life.alive()) return;
            try {
                const [names] = c.call_finish(res).deepUnpack();
                for (const n of names) if (n.startsWith(MPRIS_PREFIX)) addPlayer(n);
            } catch (e) {
                ctx.logError(e, 'MPRIS ListNames');
            }
        }
    );
    const watchId = Gio.DBus.session.signal_subscribe(
        'org.freedesktop.DBus',
        'org.freedesktop.DBus',
        'NameOwnerChanged',
        '/org/freedesktop/DBus',
        MPRIS_NS, // namespace prefix — NO trailing dot, or MATCH_ARG0_NAMESPACE never fires
        Gio.DBusSignalFlags.MATCH_ARG0_NAMESPACE,
        (conn, sender, path, iface, signal, params) => {
            const [name, oldOwner, newOwner] = params.deepUnpack();
            if (!name.startsWith(MPRIS_PREFIX)) return; // exclude the bare 'org.mpris.MediaPlayer2'
            if (newOwner) addPlayer(name);
            else if (oldOwner) removePlayer(name);
        }
    );
    life.onCleanup(() => {
        for (const c of cards.values()) c.disconnectAll();
        cards.clear();
        Gio.DBus.session.signal_unsubscribe(watchId);
    });

    return box;
}

// --- assembly -------------------------------------------------------------------


// --- the GNOME toggle grid ------------------------------------------------------
// Two columns of pill toggles, GNOME-46 style: accent-filled while ON. Only
// REAL, working switches — nothing decorative: Dark Style (the standard
// color-scheme key), Do Not Disturb (the notification daemon), Bluetooth power
// (bluetoothctl, when present), and Power Mode cycling (powerprofilesctl, when
// present). Wired/Wi-Fi state lives in the network section below it.
function buildToggleGrid(ctx, life) {
    const { Gtk, Gio, GLib } = ctx;
    // GNOME-style toggle area: rows of two SPLIT PILLS. A pill's main half is
    // the toggle; a chevron half expands an inline detail panel (Revealer)
    // right under its row. Only one panel opens at a time.
    const col = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    let row = null;
    let cells = 0;
    let filler = null; // reserves the empty half of an odd row (uniform pill widths)
    const revealers = [];
    const place = (w, revealer = null) => {
        if (cells % 2 === 0) {
            row = new Gtk.Box({ spacing: 8, homogeneous: true });
            col.append(row);
            row.append(w);
            // Reserve the second half NOW: a row left with one pill (e.g. the
            // async Bluetooth probe landing last) must not stretch full width.
            filler = new Gtk.Box();
            row.append(filler);
        } else {
            if (filler) {
                row.remove(filler);
                filler = null;
            }
            row.append(w);
        }
        cells += 1;
        if (revealer) {
            // The panel spans the full width and lives directly under the row
            // its pill sits in — append after the CURRENT row completes.
            revealer._afterRow = row;
            revealers.push(revealer);
            // Async pills (Bluetooth/Power probes) land AFTER finalize() ran;
            // their revealers must be inserted on the spot or their chevrons
            // toggle unparented panels (Sol review).
            if (finalized) insertRevealer(revealer);
        }
    };
    const insertRevealer = (r) => {
        const after = r._afterRow;
        delete r._afterRow;
        if (!after) return;
        if (col.insert_child_after) col.insert_child_after(r, after);
        else col.append(r);
    };
    let finalized = false;
    // Re-home the revealers under their rows once building is done.
    const finalize = () => {
        finalized = true;
        for (const r of revealers) insertRevealer(r);
    };
    const closeOthers = (except) => {
        for (const r of revealers) {
            if (r !== except) r.set_reveal_child(false);
        }
    };
    const mkRevealer = (child) => {
        const rev = new Gtk.Revealer({
            transition_type: Gtk.RevealerTransitionType.SLIDE_DOWN,
            transition_duration: 160,
        });
        const pad = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        pad.add_css_class('qs-sub');
        pad.append(child);
        rev.set_child(pad);
        return rev;
    };
    // A GNOME split pill: [ toggle (icon + label [+subtitle]) | chevron ].
    // With no `detail`, the whole thing is one plain pill toggle.
    const pill = (iconName, text, detail = null) => {
        const b = new Gtk.ToggleButton();
        b.add_css_class('qs-pill');
        const h = new Gtk.Box({ spacing: 8 });
        h.append(new Gtk.Image({ icon_name: iconName, pixel_size: 16 }));
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, valign: Gtk.Align.CENTER });
        const l = new Gtk.Label({ label: text, xalign: 0, hexpand: true, ellipsize: 3 });
        v.append(l);
        const sub = new Gtk.Label({ xalign: 0, ellipsize: 3, visible: false });
        sub.add_css_class('qs-subtitle');
        v.append(sub);
        h.append(v);
        b.set_child(h);
        if (!detail) return { w: b, b, l, sub, rev: null };
        b.add_css_class('qs-split-main');
        const chev = new Gtk.ToggleButton({ icon_name: 'go-next-symbolic' });
        chev.add_css_class('qs-chev');
        const rev = mkRevealer(detail);
        ctx.connect(chev, 'toggled', () => {
            if (chev.get_active()) closeOthers(rev);
            rev.set_reveal_child(chev.get_active());
            chev.set_icon_name(chev.get_active() ? 'pan-down-symbolic' : 'go-next-symbolic');
        });
        // Closing from closeOthers must un-latch the chevron too.
        ctx.connect(rev, 'notify::reveal-child', () => {
            if (!rev.get_reveal_child() && chev.get_active()) chev.set_active(false);
        });
        const wrap = new Gtk.Box();
        wrap.add_css_class('qs-split');
        b.set_hexpand(true);
        wrap.append(b);
        wrap.append(chev);
        // The chevron mirrors the toggle's checked state for the accent fill.
        const syncChecked = () => {
            if (b.get_active()) chev.add_css_class('on');
            else chev.remove_css_class('on');
        };
        ctx.connect(b, 'toggled', syncChecked);
        syncChecked();
        return { w: wrap, b, l, sub, rev, syncChecked };
    };

    // Tiling on THIS workspace — Workspaces1.SetLayout(active, mode), state
    // from the Layouts readback; the tooltip narrates on/off + what a click does.
    try {
        const WsProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Workspaces1">
  <property name="ActiveWorkspace" type="u" access="read"/>
  <property name="Layouts" type="s" access="read"/>
  <method name="SetLayout"><arg type="u" direction="in" name="workspace"/><arg type="s" direction="in" name="mode"/></method>
  <signal name="ActiveChanged"><arg type="u" name="id"/></signal>
  <signal name="LayoutsChanged"><arg type="s" name="layouts"/></signal>
</interface></node>`);
        // Chevron flyout listing the layout MODES for this workspace — same
        // anatomy as the Network/Bluetooth pills (user request). Rows are built
        // once; sync() re-marks the current mode.
        const tilingDetail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const modeRows = new Map(); // mode -> { btn, check }
        // Mode strings as the core spells them (LayoutKind::from_mode); it rejects
        // anything else, so 'tiling' here made the Tiling row do nothing.
        for (const [label, m] of [['Tiling', 'tiled'], ['Mixed', 'mixed'], ['Floating', 'floating']]) {
            const rowBtn = new Gtk.Button();
            rowBtn.add_css_class('flat');
            rowBtn.add_css_class('qs-sub-row');
            const hb = new Gtk.Box({ spacing: 8 });
            hb.append(new Gtk.Label({ label, xalign: 0, hexpand: true }));
            const check = new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14, visible: false });
            hb.append(check);
            rowBtn.set_child(hb);
            tilingDetail.append(rowBtn);
            modeRows.set(m, { btn: rowBtn, check });
        }
        const msBtn = new Gtk.Button({ label: 'Multitasking settings…' });
        msBtn.add_css_class('flat');
        msBtn.add_css_class('qs-sub-row');
        ctx.connect(msBtn, 'clicked', () => openSettingsPage(ctx, 'multitasking'));
        tilingDetail.append(msBtn);

        const { w, b, rev } = pill('view-grid-symbolic', 'Tiling', tilingDetail);
        b.set_sensitive(false);
        let applying = false;
        const tilingMode = () => {
            try {
                const path = GLib.getenv('THESHELL_CONFIG')
                    || GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
                const [ok, bytes] = GLib.file_get_contents(path);
                return tilingModeFrom(ok ? JSON.parse(new TextDecoder().decode(bytes))?.layout?.tilingMode : null);
            } catch (e) { return 'mixed'; }
        };
        WsProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Workspaces', (p, err) => {
            if (!life.alive() || err) return;
            const sync = () => {
                Gio.DBus.session.call('org.theshell.Core', '/org/theshell/Workspaces',
                    'org.freedesktop.DBus.Properties', 'GetAll',
                    new GLib.Variant('(s)', ['org.theshell.Workspaces1']),
                    new GLib.VariantType('(a{sv})'), Gio.DBusCallFlags.NONE, -1, null,
                    (conn, res) => {
                        if (!life.alive()) return;
                        try {
                            const [props] = conn.call_finish(res).deepUnpack();
                            const active = props.ActiveWorkspace?.deepUnpack?.() ?? 0;
                            let layouts = [];
                            try { layouts = JSON.parse(props.Layouts?.deepUnpack?.() ?? '[]'); } catch (e2) { /* empty */ }
                            const on = layouts[active] && layouts[active] !== 'floating';
                            applying = true;
                            b.set_active(!!on);
                            applying = false;
                            b.set_sensitive(true);
                            b.set_tooltip_text(on
                                ? 'Tiling on this workspace is turned on. Click to turn off.'
                                : 'Tiling on this workspace is turned off. Click to turn on.');
                            b._activeWs = active;
                            const cur = layouts[active] || 'floating';
                            for (const [m, r] of modeRows) r.check.set_visible(m === cur);
                        } catch (e2) { /* Core restarting */ }
                    });
            };
            for (const [m, r] of modeRows) {
                ctx.connect(r.btn, 'clicked', () => {
                    // Before the first sync there is no trustworthy workspace id —
                    // a click would target ws 0 regardless of reality (bot review).
                    if (b._activeWs === undefined) return;
                    const ws = b._activeWs;
                    p.call('SetLayout', new GLib.Variant('(us)', [ws, m]),
                        Gio.DBusCallFlags.NONE, -1, null, (pp, res) => {
                            try { pp.call_finish(res); } catch (e2) {
                                ctx.logError(e2, `qs: SetLayout(${m}) failed`);
                            }
                        });
                });
            }
            ctx.subscribeSignal(p, 'ActiveChanged', sync);
            ctx.subscribeSignal(p, 'LayoutsChanged', sync);
            sync();
            life.onOpen(sync);
            ctx.connect(b, 'toggled', () => {
                if (applying) return;
                const ws = b._activeWs ?? 0;
                p.call('SetLayout',
                    new GLib.Variant('(us)', [ws, b.get_active() ? tilingMode() : 'floating']),
                    Gio.DBusCallFlags.NONE, -1, null, (pp, res) => {
                        try { pp.call_finish(res); } catch (e2) {
                            ctx.logError(e2, 'qs: SetLayout failed');
                        }
                    });
            });
        });
        place(w, rev);
    } catch (e) { ctx.logError(e, 'qs: tiling toggle'); }

    // Network — GNOME's split pill: the toggle flips the active connection,
    // the chevron opens the connection list + a Settings link inline.
    {
        const detail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const { w, b, l, rev, syncChecked } = pill('network-wired-symbolic', 'Network', detail);
        b.set_sensitive(false);
        let active = null; // { name, type, device }
        let syncing = false;
        const relabel = () => spawn(ctx, life, ['env', 'LC_ALL=C', 'nmcli', '-t', '-f', 'NAME,TYPE,DEVICE', 'connection', 'show', '--active'], (ok, out) => {
            if (!ok || !life.alive()) return;
            const rows = out.trim().split('\n').filter(Boolean).map((line) => {
                const parts = nmFields(line);
                return { name: parts[0], type: parts[1] || '', device: parts[2] || '' };
            }).filter((c) => c.type && !c.type.includes('loopback'));
            // Keep the LAST known connection when nothing is active, so the
            // toggle can turn networking back ON (Sol review: nulling it made
            // the pill one-way).
            const nowActive = rows[0] || null;
            if (nowActive) active = nowActive;
            syncing = true;
            b.set_active(!!nowActive);
            syncing = false;
            b.set_sensitive(true);
            const wifi = nowActive && nowActive.type.includes('wireless');
            l.set_label(nowActive ? (wifi ? 'Wi-Fi' : 'Wired') : 'Network');
            syncChecked?.();
            // Detail: every known connection, tap to switch; then Settings.
            spawn(ctx, life, ['env', 'LC_ALL=C', 'nmcli', '-t', '-f', 'NAME,TYPE', 'connection', 'show'], (ok2, out2) => {
                if (!ok2 || !life.alive()) return;
                for (let c = detail.get_first_child(); c; c = detail.get_first_child()) detail.remove(c);
                const seen = new Set();
                for (const line of out2.trim().split('\n').filter(Boolean)) {
                    const [name, type] = nmFields(line);
                    if (!type || type.includes('loopback') || seen.has(name)) continue;
                    seen.add(name);
                    const rowBtn = new Gtk.Button();
                    rowBtn.add_css_class('flat');
                    rowBtn.add_css_class('qs-sub-row');
                    const hb = new Gtk.Box({ spacing: 8 });
                    hb.append(new Gtk.Image({
                        icon_name: type.includes('wireless') ? 'network-wireless-symbolic' : 'network-wired-symbolic',
                        pixel_size: 14,
                    }));
                    hb.append(new Gtk.Label({ label: name, xalign: 0, hexpand: true, ellipsize: 3 }));
                    if (nowActive && name === nowActive.name) {
                        hb.append(new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14 }));
                    }
                    rowBtn.set_child(hb);
                    ctx.connect(rowBtn, 'clicked', () => {
                        spawn(ctx, life, ['nmcli', 'connection', 'up', name], relabel);
                    });
                    detail.append(rowBtn);
                }
                const settings = new Gtk.Button({ label: 'Network Settings…' });
                settings.add_css_class('flat');
                settings.add_css_class('qs-sub-row');
                ctx.connect(settings, 'clicked', () => openSettingsPage(ctx, 'network'));
                detail.append(settings);
            });
        });
        ctx.connect(b, 'toggled', () => {
            if (syncing || !active) return;
            spawn(ctx, life, ['nmcli', 'connection', b.get_active() ? 'up' : 'down', active.name], relabel);
        });
        relabel();
        life.onOpen(relabel);
        place(w, rev);
    }

    // Dark Style — org.gnome.desktop.interface color-scheme (same key the
    // Appearance page writes; wallpaper theme:auto and GTK apps follow it).
    try {
        const src = Gio.SettingsSchemaSource.get_default();
        if (src && src.lookup('org.gnome.desktop.interface', true)) {
            const st = Gio.Settings.new('org.gnome.desktop.interface');
            const { w, b } = pill('weather-clear-night-symbolic', 'Dark Style');
            const sync = () => b.set_active(st.get_string('color-scheme') === 'prefer-dark');
            sync();
            ctx.connect(b, 'toggled', () => {
                const want = b.get_active() ? 'prefer-dark' : 'default';
                if (st.get_string('color-scheme') !== want) st.set_string('color-scheme', want);
            });
            ctx.connect(st, 'changed::color-scheme', sync);
            place(w);
        }
    } catch (e) { ctx.logError(e, 'qs: dark style toggle'); }

    // Night Light — gsettings, schema-guarded (absent on non-GNOME stacks).
    try {
        const src = Gio.SettingsSchemaSource.get_default();
        if (src && src.lookup('org.gnome.settings-daemon.plugins.color', true)) {
            const st = Gio.Settings.new('org.gnome.settings-daemon.plugins.color');
            const { w, b } = pill('night-light-symbolic', 'Night Light');
            const sync = () => b.set_active(st.get_boolean('night-light-enabled'));
            sync();
            ctx.connect(b, 'toggled', () => {
                if (st.get_boolean('night-light-enabled') !== b.get_active()) {
                    st.set_boolean('night-light-enabled', b.get_active());
                }
            });
            ctx.connect(st, 'changed::night-light-enabled', sync);
            place(w);
        }
    } catch (e) { ctx.logError(e, 'qs: night light toggle'); }

    // Do Not Disturb — the notification daemon's shell interface.
    try {
        const DndProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Notifications1">
  <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
  <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
  <signal name="Changed"/>
</interface></node>`);
        const { w, b } = pill('notifications-disabled-symbolic', 'Do Not Disturb');
        b.set_sensitive(false); // until the daemon answers — a click before the
        // handler exists would flip the visual with nothing behind it
        let applying = false;
        DndProxy(Gio.DBus.session, 'org.theshell.Notifications', '/org/theshell/Notifications',
            (p, err) => {
                if (!life.alive() || err) return;
                b.set_sensitive(true);
                const sync = () => p.GetDndRemote((r, e2) => {
                    if (!life.alive() || e2) return;
                    applying = true;
                    b.set_active(r?.[0] === true);
                    applying = false;
                });
                ctx.subscribeSignal(p, 'Changed', sync);
                sync();
                ctx.connect(b, 'toggled', () => {
                    if (applying) return;
                    p.SetDndRemote(b.get_active(), (_r, e3) => {
                        if (e3) sync(); // backend refused — snap the pill back
                    });
                });
            });
        place(w);
    } catch (e) { ctx.logError(e, 'qs: dnd toggle'); }

    // Bluetooth — split pill: toggle = power, chevron = paired devices inline.
    hasExe(ctx, life, 'bluetoothctl', (ok) => {
        if (!ok || !life.alive()) return;
        spawn(ctx, life, ['bluetoothctl', 'show'], (ok2, out) => {
            if (!ok2 || !life.alive() || !out.includes('Controller')) return;
            const detail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
            const { w, b, rev, syncChecked } = pill('bluetooth-active-symbolic', 'Bluetooth', detail);
            let syncing = false;
            const seed = (text) => {
                syncing = true;
                b.set_active(/Powered:\s*yes/.test(text));
                syncing = false;
                syncChecked?.();
            };
            seed(out);
            const refreshDevices = () => spawn(ctx, life, ['bluetoothctl', 'devices', 'Paired'], (okD, outD) => {
                if (!life.alive()) return;
                for (let c = detail.get_first_child(); c; c = detail.get_first_child()) detail.remove(c);
                const rows = okD ? outD.trim().split('\n').filter((ln) => ln.startsWith('Device ')) : [];
                for (const ln of rows) {
                    const m = ln.match(/^Device (\S+) (.+)$/);
                    if (!m) continue;
                    const [, mac, name] = m;
                    const rowBtn = new Gtk.Button();
                    rowBtn.add_css_class('flat');
                    rowBtn.add_css_class('qs-sub-row');
                    const hb = new Gtk.Box({ spacing: 8 });
                    hb.append(new Gtk.Image({ icon_name: 'bluetooth-symbolic', pixel_size: 14 }));
                    hb.append(new Gtk.Label({ label: name, xalign: 0, hexpand: true, ellipsize: 3 }));
                    rowBtn.set_child(hb);
                    ctx.connect(rowBtn, 'clicked', () => {
                        spawn(ctx, life, ['bluetoothctl', 'connect', mac], () => {});
                    });
                    detail.append(rowBtn);
                }
                if (!rows.length) {
                    const none = new Gtk.Label({ label: 'No paired devices', xalign: 0 });
                    none.add_css_class('qs-sub-dim');
                    detail.append(none);
                }
                const settings = new Gtk.Button({ label: 'Bluetooth Settings…' });
                settings.add_css_class('flat');
                settings.add_css_class('qs-sub-row');
                ctx.connect(settings, 'clicked', () => openSettingsPage(ctx, 'bluetooth'));
                detail.append(settings);
            });
            refreshDevices();
            ctx.connect(b, 'toggled', () => {
                if (syncing) return;
                spawn(ctx, life, ['bluetoothctl', 'power', b.get_active() ? 'on' : 'off'], (okP) => {
                    if (!okP && life.alive()) {
                        // Command failed — reconcile the pill to real state.
                        spawn(ctx, life, ['bluetoothctl', 'show'], (ok3, out3) => {
                            if (ok3 && life.alive()) seed(out3);
                        });
                    }
                });
            });
            // External power flips (settings app, another device) go stale
            // otherwise — re-probe every time the panel opens.
            life.onOpen(() => {
                spawn(ctx, life, ['bluetoothctl', 'show'], (ok3, out3) => {
                    if (ok3 && life.alive()) seed(out3);
                });
                refreshDevices();
            });
            place(w, rev);
        });
    });

    // Power Mode — split pill: label + CURRENT PROFILE subtitle; the toggle
    // cycles, the chevron lists the machine's profiles for a direct pick.
    hasExe(ctx, life, 'powerprofilesctl', (ok) => {
        if (!ok || !life.alive()) return;
        const detail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const { w, b, sub, rev, syncChecked } = pill('power-profile-balanced-symbolic', 'Power Mode', detail);
        b.set_sensitive(false);
        let order = ['balanced'];
        const rebuildDetail = (current) => {
            for (let c = detail.get_first_child(); c; c = detail.get_first_child()) detail.remove(c);
            for (const prof of order) {
                const rowBtn = new Gtk.Button();
                rowBtn.add_css_class('flat');
                rowBtn.add_css_class('qs-sub-row');
                const hb = new Gtk.Box({ spacing: 8 });
                hb.append(new Gtk.Label({ label: prof, xalign: 0, hexpand: true }));
                if (prof === current) hb.append(new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14 }));
                rowBtn.set_child(hb);
                ctx.connect(rowBtn, 'clicked', () => spawn(ctx, life, ['powerprofilesctl', 'set', prof], relabel));
                detail.append(rowBtn);
            }
        };
        const relabel = () => spawn(ctx, life, ['powerprofilesctl', 'get'], (ok2, out) => {
            if (!ok2 || !life.alive()) return;
            const cur = out.trim();
            sub.set_label(cur.replace('power-saver', 'saver'));
            sub.set_visible(true);
            b.set_active(cur !== 'balanced');
            syncChecked?.();
            rebuildDetail(cur);
        });
        spawn(ctx, life, ['powerprofilesctl', 'list'], (okL, outL) => {
            if (!okL || !life.alive()) return;
            const found = [...outL.matchAll(/^[* ]*\s*([a-z-]+):/gm)].map((m) => m[1]);
            if (found.length) order = found;
            b.set_sensitive(true);
            relabel();
        });
        ctx.connect(b, 'clicked', () => {
            spawn(ctx, life, ['powerprofilesctl', 'get'], (ok2, out) => {
                if (!ok2 || !life.alive() || !order.length) return;
                const next = order[(order.indexOf(out.trim()) + 1) % order.length];
                spawn(ctx, life, ['powerprofilesctl', 'set', next], relabel);
            });
        });
        relabel();
        life.onOpen(relabel);
        place(w, rev);
    });

    finalize();
    return col;
}

// Open the settings app (optionally on a page) — the exact spawn the header's
// gear button uses: Core display handed via CORE_WAYLAND_DISPLAY, detached
// via setsid so the popover closing doesn't reap it.
function openSettingsPage(ctx, page) {
    const { Gio, GLib } = ctx;
    try {
        const root = GLib.getenv('THESHELL_ROOT');
        const selfDir = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
        const script = root
            ? GLib.build_filenamev([root, 'the-settings', 'run-settings.sh'])
            : GLib.build_filenamev([selfDir, '..', '..', '..', 'the-settings', 'run-settings.sh']);
        const launcher = Gio.SubprocessLauncher.new(Gio.SubprocessFlags.NONE);
        const env = GLib.get_environ().filter((v) => !v.startsWith('CORE_WAYLAND_DISPLAY='));
        env.push(`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`);
        launcher.set_environ(env);
        launcher.spawnv(page ? ['setsid', script, page] : ['setsid', script]);
    } catch (e) {
        ctx.logError(e, 'qs: open settings page');
    }
}

// The fields of one `nmcli -t` line. Terse mode escapes a literal ':' in a
// value as '\:' and a '\' as '\\', so a split on ':' truncated "VPN: Work" to
// "VPN\" and its type to " Work". Walk the characters instead of a regex: a
// value ending in an escaped backslash right before a separator is still one
// value and one separator.
function nmFields(line) {
    const out = [];
    let cur = '';
    for (let i = 0; i < line.length; i++) {
        const c = line[i];
        if (c === '\\' && i + 1 < line.length) cur += line[++i];
        else if (c === ':') { out.push(cur); cur = ''; }
        else cur += c;
    }
    out.push(cur);
    return out;
}

export function enable(ctx) {
    const { Gtk } = ctx;

    // Per-instance lifecycle: `disposed` + a shared Cancellable, armed synchronously so every
    // async probe/callback can bail after a reload (no orphaned children, no post-dispose work).
    let disposed = false;
    const cancel = new ctx.Gio.Cancellable();
    const openHooks = [];
    ctx.onCleanup(() => {
        disposed = true;
        cancel.cancel();
        openHooks.length = 0;
    });
    const life = {
        cancel,
        alive: () => !disposed,
        onCleanup: (fn) => ctx.onCleanup(fn),
        onOpen: (fn) => openHooks.push(fn),
        // Close the quick-settings popover — used by actions that open another
        // surface (Settings, the screenshot UI): leaving the popover up put it in
        // the way, and its grab ate the first Esc meant for the new surface
        // (user report). Assigned once the popover exists below.
        close: () => {},
        // Close, then run fn once the popover has actually unmapped (freeze-safe).
        closeThen: (fn) => fn(),
    };

    const btn = new Gtk.MenuButton({ icon_name: 'emblem-system-symbolic', tooltip_text: 'System controls' });
    btn.update_property([Gtk.AccessibleProperty.LABEL], ['System controls']);

    // --- the GNOME-style indicator aggregate -------------------------------------
    // The button shows LIVE STATUS icons, GNOME-ordered: camera/screen-capture
    // and microphone in-use (privacy), network with Wi-Fi strength, Bluetooth
    // when connected, Do Not Disturb, speaker volume, and an ALWAYS-VISIBLE
    // power icon — GNOME's cue that this button is where session/power actions
    // live (it also guarantees the button never goes blank, so no gear
    // fallback is needed).
    // Self-contained lightweight polling: 10s + on panel open. All probes run
    // under LC_ALL=C (nmcli localizes STATE, wpctl obeys LC_NUMERIC — "0,50" on
    // this very machine's German locale), and each indicator carries a
    // generation counter so a slow stale callback can't overwrite newer state.
    {
        const strip = new Gtk.Box({ spacing: 11 }); // GNOME-cluster air between status icons
        const camIcon = new Gtk.Image({ icon_name: 'camera-web-symbolic', pixel_size: 14, visible: false });
        const micIcon = new Gtk.Image({ icon_name: 'audio-input-microphone-symbolic', pixel_size: 14, visible: false });
        const netIcon = new Gtk.Image({ icon_name: 'network-offline-symbolic', pixel_size: 14, visible: false });
        const btIcon = new Gtk.Image({ icon_name: 'bluetooth-active-symbolic', pixel_size: 14, visible: false });
        const dndIcon = new Gtk.Image({ icon_name: 'notifications-disabled-symbolic', pixel_size: 14, visible: false });
        const volIcon = new Gtk.Image({ icon_name: 'audio-volume-high-symbolic', pixel_size: 14, visible: false });
        const powerIcon = new Gtk.Image({ icon_name: 'system-shutdown-symbolic', pixel_size: 14 });
        for (const i of [camIcon, micIcon, netIcon, btIcon, dndIcon, volIcon, powerIcon]) strip.append(i);
        btn.set_child(strip);
        camIcon.set_tooltip_text('Camera or screen capture in use');
        micIcon.set_tooltip_text('Microphone in use');
        dndIcon.set_tooltip_text('Do Not Disturb');

        const wifiStrengthIcon = (signal) => {
            if (signal > 80) return 'network-wireless-signal-excellent-symbolic';
            if (signal > 55) return 'network-wireless-signal-good-symbolic';
            if (signal > 30) return 'network-wireless-signal-ok-symbolic';
            if (signal > 5) return 'network-wireless-signal-weak-symbolic';
            return 'network-wireless-signal-none-symbolic';
        };

        let netGen = 0;
        const refreshNet = () => {
            const g = ++netGen;
            probeSpawn(ctx, life, ['env', 'LC_ALL=C', 'nmcli', '-t', '-f', 'TYPE,STATE', 'device'], (ok, out) => {
                if (g !== netGen) return; // a newer probe owns the icon now
                if (!ok) {
                    // NM gone (or restarting): stale "connected" would lie.
                    netIcon.set_visible(false);
                    netIcon.set_tooltip_text(null);
                    return;
                }
                const lines = out.trim().split('\n').map((l) => l.split(':'));
                const wifiUp = lines.some(([t, s]) => t === 'wifi' && s?.startsWith('connected'));
                const wiredUp = lines.some(([t, s]) =>
                    (t === 'ethernet' || t === '802-3-ethernet') && s?.startsWith('connected'));
                netIcon.set_visible(true);
                if (wifiUp) {
                    // Active AP strength for the true GNOME look.
                    probeSpawn(ctx, life, ['env', 'LC_ALL=C', 'nmcli', '-t', '-f', 'IN-USE,SIGNAL', 'dev', 'wifi'], (ok2, out2) => {
                        if (g !== netGen) return;
                        let signal = null;
                        if (ok2) {
                            const act = out2.trim().split('\n').find((l) => l.startsWith('*'));
                            const s = parseInt(act?.split(':')[1] ?? '', 10);
                            if (Number.isFinite(s)) signal = Math.max(0, Math.min(100, s));
                        }
                        if (signal === null) {
                            // Mid-transition / scan unavailable: an honest
                            // generic beats a fabricated "excellent".
                            netIcon.set_from_icon_name('network-wireless-symbolic');
                            netIcon.set_tooltip_text('Wi-Fi');
                        } else {
                            netIcon.set_from_icon_name(wifiStrengthIcon(signal));
                            netIcon.set_tooltip_text(`Wi-Fi ${signal}%`);
                        }
                    });
                } else if (wiredUp) {
                    netIcon.set_from_icon_name('network-wired-symbolic');
                    netIcon.set_tooltip_text('Wired');
                } else {
                    netIcon.set_from_icon_name('network-offline-symbolic');
                    netIcon.set_tooltip_text('Offline');
                }
            });
        };

        let btGen = 0;
        const refreshBt = () => {
            const g = ++btGen;
            probeSpawn(ctx, life, ['env', 'LC_ALL=C', 'bluetoothctl', 'devices', 'Connected'], (ok, out) => {
                if (g !== btGen) return;
                // GNOME-style conditional: shown only while something is
                // connected. Count only real device lines (MAC-shaped).
                const n = ok
                    ? out.trim().split('\n')
                        .filter((l) => /^Device ([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2} /.test(l)).length
                    : 0;
                btIcon.set_visible(n > 0);
                btIcon.set_tooltip_text(n > 0 ? `Bluetooth: ${n} device${n === 1 ? '' : 's'}` : null);
            });
        };

        let volGen = 0;
        const refreshVol = () => {
            const g = ++volGen;
            probeSpawn(ctx, life, ['env', 'LC_ALL=C', 'wpctl', 'get-volume', '@DEFAULT_AUDIO_SINK@'], (ok, out) => {
                if (g !== volGen) return;
                // Comma accepted as defense-in-depth should LC_ALL not stick.
                const m = ok && out.match(/Volume:\s*([0-9]+[.,]?[0-9]*)(\s*\[MUTED\])?/);
                if (!m) {
                    volIcon.set_visible(false);
                    volIcon.set_tooltip_text(null);
                    return;
                }
                volIcon.set_visible(true);
                const pct = Math.round(parseFloat(m[1].replace(',', '.')) * 100);
                volIcon.set_from_icon_name(m[2] ? 'audio-volume-muted-symbolic'
                    : pct < 34 ? 'audio-volume-low-symbolic'
                    : pct < 67 ? 'audio-volume-medium-symbolic'
                    : 'audio-volume-high-symbolic');
                volIcon.set_tooltip_text(m[2] ? 'Muted' : `Volume ${pct}%`);
            });
        };

        // Privacy indicators, GNOME-style: pipewire capture STREAMS are the
        // truth — Stream/Input/Audio = something is recording audio (mic),
        // Stream/Input/Video = something is consuming video (camera or a
        // screen capture). One pw-cli listing covers both.
        let privGen = 0;
        const refreshPrivacy = () => {
            const g = ++privGen;
            probeSpawn(ctx, life, ['env', 'LC_ALL=C', 'pw-cli', 'ls', 'Node'], (ok, out) => {
                if (g !== privGen) return;
                const mic = ok && out.includes('Stream/Input/Audio');
                const cam = ok && out.includes('Stream/Input/Video');
                micIcon.set_visible(mic);
                camIcon.set_visible(cam);
            });
        };

        const refreshAll = () => {
            refreshNet();
            refreshBt();
            refreshVol();
            refreshPrivacy();
        };
        refreshAll();
        ctx.timeoutAddSeconds(10, () => {
            if (!life.alive()) return ctx.GLib.SOURCE_REMOVE;
            refreshAll();
            return ctx.GLib.SOURCE_CONTINUE;
        });
        life.onOpen(refreshAll); // panel open = freshest icons

        // Do Not Disturb — event-driven from the notification daemon's shell
        // interface (Changed fires on every DND flip); one initial fetch.
        try {
            // NOTE: enable() destructures only Gtk from ctx — Gio must come
            // from ctx here or the whole block dies as a silent ReferenceError.
            const DndProxy = ctx.Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Notifications1">
  <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
  <signal name="Changed"/>
</interface></node>`);
            DndProxy(ctx.Gio.DBus.session, 'org.theshell.Notifications', '/org/theshell/Notifications',
                (p, err) => {
                    if (!life.alive() || err) return;
                    const syncDnd = () => p.GetDndRemote((result, e2) => {
                        if (!life.alive()) return;
                        dndIcon.set_visible(!e2 && result?.[0] === true);
                    });
                    ctx.subscribeSignal(p, 'Changed', syncDnd);
                    syncDnd();
                });
        } catch (e) { /* nested without the daemon: no DND icon */ }
    }

    const pop = new Gtk.Popover();
    pop.add_css_class('theshell-menu');
    pop.add_css_class('quick-settings');
    const panel = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 12,
        margin_bottom: 12,
        margin_start: 12,
        margin_end: 12,
    });
    panel.set_size_request(PANEL_WIDTH, -1); // Popover shrinks to content otherwise → sliders collapse

    const EDGE = {
        top: Gtk.PositionType.BOTTOM,
        bottom: Gtk.PositionType.TOP,
        left: Gtk.PositionType.RIGHT,
        right: Gtk.PositionType.LEFT,
    };
    const place = () => pop.set_position(EDGE[ctx.barEdge] ?? Gtk.PositionType.BOTTOM);
    place();
    ctx.connect(btn, 'notify::active', () => {
        if (!btn.get_active()) return;
        place(); // re-read the edge so a live edge flip tracks (matches settings-gear)
        for (const h of openHooks) {
            try {
                h();
            } catch (e) {
                ctx.logError(e, 'open-refresh threw');
            }
        }
    });

    // Each builder is optional + isolated: a throw is caught and that section is dropped, so
    // one broken subsystem can never blank the panel.
    // buildNetwork intentionally absent: the Network split-pill's flyout carries
    // the connection list + Settings link, so a bottom section would duplicate it.
    for (const build of [buildHeader, buildVolume, buildBrightness, buildToggleGrid, buildMedia]) {
        let w = null;
        try {
            w = build(ctx, life);
        } catch (e) {
            ctx.logError(e, 'section builder threw');
        }
        if (w) panel.append(w);
    }

    pop.set_child(panel);
    life.close = () => {
        try {
            pop.popdown();
        } catch (e) { /* already down */ }
    };
    // Close, then act only once the popover is genuinely gone: the screenshot
    // tool freezes the frame the moment it opens, and firing while the popover
    // was still fading captured the popover itself (user report). 'closed' +
    // ~90ms covers the unmap commit reaching the compositor; a 400ms fallback
    // guarantees the action fires even if 'closed' got swallowed.
    life.closeThen = (fn) => {
        const { GLib } = ctx;
        let fired = false;
        let closedId = 0;
        const done = () => {
            if (fired) return;
            fired = true;
            if (closedId) {
                pop.disconnect(closedId); // the fallback path must not leak a handler
                closedId = 0;
            }
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 90, () => {
                if (life.alive()) fn(); // never fire into a disposed extension (bot)
                return GLib.SOURCE_REMOVE;
            });
        };
        if (!pop.get_visible()) {
            done();
            return;
        }
        closedId = pop.connect('closed', () => done());
        try {
            pop.popdown();
        } catch (e) {
            done();
        }
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 400, () => {
            if (life.alive()) done();
            return GLib.SOURCE_REMOVE;
        });
    };
    btn.set_popover(pop);
    return btn;
}

export function disable() {
    // The Popover is owned by the MenuButton; ctx frees timers/handlers/subprocesses/subs, and
    // life's onCleanup cancels in-flight async ops + kills the pactl-subscribe child.
}
