import { barPopover, positionAway } from '../../popover.js';
import { lockText, watchLock } from '../../../workspace-theme/agent-lock.js';
import { bytesPart } from '../../../workspace-theme/bytes.js';
import System from 'system';

const BUS = 'org.workspacedesktop.Core';
const PATH = '/org/workspacedesktop/AgentWorkspaces';
const IFACE = 'org.workspacedesktop.AgentWorkspaces1';
const HEADER = 256;
const DECODER = new TextDecoder();

export function elapsed(seconds) {
    const mins = Math.floor(seconds / 60);
    if (!mins) return Math.floor(seconds) + 's';
    return mins < 60 ? mins + 'm' : Math.floor(mins / 60) + 'h ' + (mins % 60) + 'm';
}

export function appName(header) {
    const end = header.indexOf(0, 1);
    const id = DECODER.decode(header.subarray(1, end < 0 ? HEADER : end));
    return id.split('.').pop().replace(/[\p{Cc}\p{Cf}]/gu, '').trim().slice(0, 48);
}

export function enable(ctx) {
    const { Gtk, Gdk, Gio, GLib } = ctx;
    const bus = Gio.DBus.session;
    const root = new Gtk.Box({ visible: false, spacing: 2, valign: Gtk.Align.CENTER });
    const runs = new Map();
    const cancel = new Gio.Cancellable();
    let generation = 0;
    let active = null;
    let hover = 0;
    let hide = 0;
    let clock = 0;
    let confirming = false;
    let gcId = 0;
    let staleBytes = 0;

    // SpiderMonkey does not see the kernel mmap held by Gdk.MemoryTexture and
    // GLib.MappedFile wrappers. Collect once an idle turn arrives after frames
    // are replaced so dead preview mappings do not pile up between GCs. One
    // collection per 4 MiB is about one for every eight preview frames.
    function releaseFrames(bytes) {
        staleBytes += bytes;
        if (gcId || staleBytes < 4 * 1024 * 1024) return;
        gcId = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
            gcId = 0;
            staleBytes = 0;
            System.gc();
            return GLib.SOURCE_REMOVE;
        });
    }

    // Agents' apps freeze while it is closed. Only there next to a run.
    const lockButton = new Gtk.Button({ icon_name: 'changes-allow-symbolic', valign: Gtk.Align.CENTER });
    lockButton.add_css_class('flat');
    root.append(lockButton);
    let lockState = null;
    function showLock(state) {
        lockState = state;
        const locked = !!state?.locked;
        lockButton.set_icon_name(locked ? 'changes-prevent-symbolic' : 'changes-allow-symbolic');
        const text = locked ? `${lockText(state)}. Click to unlock AI workspaces.` : 'Lock AI workspaces';
        lockButton.set_tooltip_text(text);
        lockButton.update_property([Gtk.AccessibleProperty.LABEL], [text]);
        lockButton.set_visible(!!state);
        for (const run of runs.values()) showDot(run);
        describe();
    }
    const lock = watchLock(ctx, showLock, e => ctx.logError(e, 'Lock'));
    ctx.connect(lockButton, 'clicked', () => { if (lockState) lock.set(!lockState.locked); });

    function request(action, id, output, done, failed) {
        bus.call_with_unix_fd_list(BUS, PATH, IFACE, 'Request',
            new GLib.Variant('(sss)', [action, id, output]), new GLib.VariantType('(h)'),
            Gio.DBusCallFlags.NO_AUTO_START, 7000, null, cancel, (conn, res) => {
                let fd = -1;
                try {
                    const [reply, list] = conn.call_with_unix_fd_list_finish(res);
                    const [handle] = reply.deepUnpack();
                    const descriptors = list.steal_fds();
                    fd = descriptors[handle];
                    descriptors.forEach((v, i) => { if (i !== handle) GLib.close(v); });
                    if (cancel.is_cancelled() || !done) return;
                    if (action === 'subscribe') {
                        const socket = Gio.Socket.new_from_fd(fd);
                        fd = -1;
                        done(socket);
                    } else {
                        done(GLib.MappedFile.new_from_fd(fd, false).get_bytes());
                    }
                } catch (e) {
                    if (!cancel.is_cancelled()) {
                        if (failed) failed(e);
                        else ctx.logError(e, action);
                    }
                } finally {
                    if (fd >= 0) GLib.close(fd);
                }
            });
    }

    function connector() {
        const surface = root.get_native()?.get_surface();
        return surface ? root.get_display().get_monitor_at_surface(surface)?.get_connector() || '' : '';
    }

    // Only the empty child participates in measurement. The image's natural
    // size must never stretch the bar when the first texture arrives.
    function picture(width, height) {
        const box = new Gtk.Overlay({ overflow: Gtk.Overflow.HIDDEN });
        box.add_css_class('agent-picture');
        box.set_child(new Gtk.Box({ width_request: width, height_request: height }));
        const image = new Gtk.Picture({ can_shrink: true, can_target: false, content_fit: Gtk.ContentFit.CONTAIN });
        box.add_overlay(image);
        return { box, image };
    }

    const pop = barPopover(Gtk, { autohide: false });
    pop.add_css_class('workspace-menu');
    pop.set_parent(root);
    const panel = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10,
        margin_start: 6, margin_end: 6, margin_top: 6, margin_bottom: 6 });
    const large = picture(336, 189);
    const row = new Gtk.Box({ spacing: 10 });
    const info = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true, spacing: 3 });
    const title = new Gtk.Label({ xalign: 0 });
    title.add_css_class('heading');
    const details = new Gtk.Label({ xalign: 0, ellipsize: 3, max_width_chars: 28 });
    details.add_css_class('dim-label');
    const stop = new Gtk.Button({ label: 'Stop', valign: Gtk.Align.CENTER });
    stop.add_css_class('destructive-action');
    info.append(title);
    info.append(details);
    row.append(info);
    row.append(stop);
    // The user's choice for this run while the screen is dark or locked.
    const darkRow = new Gtk.Box({ spacing: 10 });
    const darkLabel = new Gtk.Label({ label: 'Keep working while the screen is off',
        xalign: 0, hexpand: true, wrap: true, max_width_chars: 30 });
    const darkSwitch = new Gtk.Switch({ valign: Gtk.Align.CENTER });
    darkSwitch.update_property([Gtk.AccessibleProperty.LABEL], ['Keep working while the screen is off']);
    darkRow.append(darkLabel);
    darkRow.append(darkSwitch);
    let showingDark = false;
    panel.append(large.box);
    panel.append(row);
    panel.append(darkRow);
    pop.set_child(panel);

    function clearTimers() {
        if (hover) ctx.timeoutRemove(hover);
        if (hide) ctx.timeoutRemove(hide);
        hover = hide = 0;
    }
    function close() {
        clearTimers();
        if (clock) ctx.timeoutRemove(clock);
        clock = 0;
        active = null;
        pop.popdown();
        large.image.set_paintable(null);
    }
    function leave() {
        clearTimers();
        if (active) hide = ctx.timeoutAdd(220, () => { hide = 0; close(); });
    }
    function describe() {
        if (!active) return;
        const age = elapsed((GLib.get_monotonic_time() - active.start) / 1e6);
        title.set_label('Agent ' + active.number);
        const state = lockState?.locked && active.state !== 'finished' ? 'frozen' : active.state;
        details.set_label([active.app, state, age].filter(Boolean).join(' · '));
        large.image.set_paintable(active.image.get_paintable());
        showingDark = true;
        darkSwitch.set_active(active.dark !== false);
        showingDark = false;
        darkRow.set_visible(typeof active.dark === 'boolean');
        darkRow.set_sensitive(!['finished', 'failed'].includes(active.state));
    }
    function show(run) {
        clearTimers();
        if (active !== run) {
            confirming = false;
            stop.set_label('Stop');
            stop.set_sensitive(run.state !== 'finished');
        }
        active = run;
        const [ok, bounds] = run.button.compute_bounds(root);
        if (ok) pop.set_pointing_to(new Gdk.Rectangle({
            x: Math.round(bounds.get_x()), y: Math.round(bounds.get_y()),
            width: Math.round(bounds.get_width()), height: Math.round(bounds.get_height()),
        }));
        describe();
        if (!clock) clock = ctx.timeoutAddSeconds(1, () => { describe(); return true; });
        pop.popup();
    }
    function watch(run) {
        close();
        if (run?.phase === 'live') request('watch', run.id, connector());
    }
    const motion = new Gtk.EventControllerMotion();
    ctx.connect(motion, 'enter', clearTimers);
    ctx.connect(motion, 'leave', leave);
    pop.add_controller(motion);
    const click = new Gtk.GestureClick({ button: 1 });
    ctx.connect(click, 'released', () => watch(active));
    large.box.add_controller(click);
    ctx.connect(stop, 'clicked', () => {
        if (!active) return;
        if (!confirming) {
            confirming = true;
            stop.set_label('Stop agent?');
            return;
        }
        const id = active.id;
        close();
        request('stop', id, '');
    });
    ctx.connect(darkSwitch, 'notify::active', () => {
        if (showingDark || !active) return;
        const run = active;
        const on = darkSwitch.get_active();
        run.dark = on;
        request(on ? 'work-dark' : 'pause-dark', run.id, '', null, (e) => {
            ctx.logError(e, 'Keep working while the screen is off');
            refresh();
        });
    });

    function showDot(run) {
        const still = lockState?.locked && ['starting', 'working'].includes(run.state);
        run.dot.set_css_classes(['agent-run-dot', still ? 'idle' : run.state]);
    }

    function update(run, state, app = '') {
        if (state === run.state && app === run.app) return;
        run.app = app;
        run.state = state;
        showDot(run);
        run.button.update_property([Gtk.AccessibleProperty.LABEL],
            [['Agent ' + run.number, app, state].filter(Boolean).join(', ')]);
        if (active === run) describe();
    }

    function disconnect(run) {
        run.ticket++;
        if (hover) { ctx.timeoutRemove(hover); hover = 0; }
        if (run.tick) run.button.remove_tick_callback(run.tick);
        run.tick = 0;
        run.connection?.close(null);
        run.connection = null;
        if (run.image.get_paintable()) {
            run.image.set_paintable(null);
            releaseFrames(run.w * run.h * 4 + HEADER);
        }
        if (active === run) close();
    }

    function subscribe(run) {
        if (run.phase !== 'live' || !run.button.get_mapped()) return;
        const ticket = ++run.ticket;
        const current = () => ticket === run.ticket;
        const failed = e => {
            if (!current()) return;
            const lasting = String(e).match(/Suspended|UnknownRun/);
            if (e && !lasting) ctx.logError(e, 'Preview');
            disconnect(run);
            // A busy Core can miss the time limit once. disconnect() moved the
            // ticket on, and so does everything that ends or replaces this wait.
            const waiting = run.ticket;
            if (!lasting && run.retries-- > 0) {
                ctx.timeoutAddSeconds(5, () => { if (waiting === run.ticket) subscribe(run); });
            }
        };
        request('subscribe', run.id, connector() + '\n' + (ctx.barNamespace || ''), socket => {
            if (!current()) { socket.close(); return; }
            socket.set_blocking(false);
            const conn = socket.connection_factory_create_connection();
            run.connection = conn;
            // A hidden bar gets no frame callbacks until it is visible again.
            function nextFrame() {
                if (!current()) return;
                run.tick = run.button.add_tick_callback(() => {
                    run.tick = 0;
                    receive();
                    return false;
                });
            }
            function receive() {
                if (!current()) return;
                try {
                    socket.send(new Uint8Array([1]), null);
                    conn.get_input_stream().read_bytes_async(1, GLib.PRIORITY_DEFAULT, cancel, (input, result) => {
                        if (!current()) return;
                        try {
                            if (!input.read_bytes_finish(result).get_size()) { failed(); return; }
                            request('preview', run.id, '', bytes => {
                                if (!current()) return;
                                const length = run.w * run.h * 4;
                                if (bytes.get_size() !== length + HEADER) { failed(); return; }
                                const header = bytesPart(bytes, 0, HEADER).get_data();
                                const pixels = bytesPart(bytes, HEADER, length);
                                const replaced = run.image.get_paintable() !== null;
                                run.image.set_paintable(Gdk.MemoryTexture.new(run.w, run.h,
                                    Gdk.MemoryFormat.R8G8B8A8_PREMULTIPLIED, pixels, run.w * 4));
                                if (replaced) releaseFrames(length + HEADER);
                                run.retries = 5;
                                update(run, header[0] ? 'working' : 'idle', appName(header));
                                if (active === run) describe();
                                nextFrame();
                            }, e => {
                                // Core may drop the frame after it tells us about it.
                                if (String(e).includes('Unavailable')) nextFrame();
                                else failed(e);
                            });
                        } catch (e) { ctx.logError(e, 'Preview'); failed(); }
                    });
                } catch (e) { ctx.logError(e, 'Preview connection'); failed(); }
            }
            receive();
        }, failed);
    }

    function add(row) {
        const button = new Gtk.Button({ focusable: true, valign: Gtk.Align.CENTER, halign: Gtk.Align.CENTER });
        button.set_css_classes(['flat', 'agent-run']);
        const { box, image } = picture(1, 1);
        const dot = new Gtk.Box({ halign: Gtk.Align.END, valign: Gtk.Align.END, can_target: false });
        box.add_overlay(dot);
        button.set_child(box);
        const run = { ...row, button, image, dot, ticket: 0, retries: 5, phase: row.state,
            start: GLib.get_monotonic_time() - row.age * 1e6 };
        runs.set(row.id, run);
        update(run, row.state === 'live' ? 'starting' : row.state);
        // These controllers belong to one run and leave with its button.
        const m = new Gtk.EventControllerMotion();
        m.connect('enter', () => {
            clearTimers();
            if (active) show(run);
            else hover = ctx.timeoutAdd(300, () => { hover = 0; show(run); });
        });
        m.connect('leave', leave);
        button.add_controller(m);
        const keys = new Gtk.EventControllerKey();
        let deleteHeld = false;
        button.connect('notify::has-focus', () => { if (!button.has_focus) deleteHeld = false; });
        keys.connect('key-released', (_controller, key) => {
            if (key === Gdk.KEY_Delete) deleteHeld = false;
        });
        keys.connect('key-pressed', (_controller, key) => {
            if (key === Gdk.KEY_Escape) close();
            else if (key === Gdk.KEY_Down) show(run);
            else if (key === Gdk.KEY_Delete) {
                if (deleteHeld) return true;
                deleteHeld = true;
                show(run);
                stop.emit('clicked');
            }
            else return false;
            return true;
        });
        button.add_controller(keys);
        button.connect('clicked', () => watch(run));
        button.connect('map', () => subscribe(run));
        button.connect('unmap', () => disconnect(run));
        root.append(button);
    }

    function layout() {
        const vertical = ['left', 'right'].includes(ctx.barEdge);
        root.set_orientation(vertical ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL);
        pop.set_position(positionAway(Gtk, ctx.barEdge));
        const size = Math.max(10, Math.min(36, (ctx.barSize || 32) - 10));
        for (const r of runs.values()) {
            const scale = vertical ? size / r.w : Math.min(size / r.h, 64 / r.w);
            r.button.get_child().get_child().set_size_request(Math.max(1, Math.round(r.w * scale)),
                Math.max(1, Math.round(r.h * scale)));
        }
    }

    function apply(rows) {
        for (const [id, run] of runs) {
            const row = rows.find(r => r.id === id && r.state === run.phase && r.epoch === run.epoch);
            if (row) {
                run.dark = row.dark;
                continue;
            }
            disconnect(run);
            root.remove(run.button);
            runs.delete(id);
        }
        let previous = null;
        for (const row of rows.sort((a, b) => a.number - b.number)) {
            if (!runs.has(row.id)) add(row);
            const button = runs.get(row.id).button;
            root.reorder_child_after(button, previous);
            previous = button;
        }
        root.reorder_child_after(lockButton, previous);
        layout();
        root.set_visible(runs.size > 0);
        if (active && runs.get(active.id) !== active) close();
        else describe();
    }
    function refresh() {
        const version = ++generation;
        request('status', '', '', bytes => {
            if (version === generation) apply(JSON.parse(DECODER.decode(bytes.get_data())));
        }, () => { if (version === generation) apply([]); });
    }
    const signal = bus.signal_subscribe(BUS, IFACE, 'Changed', PATH, null, Gio.DBusSignalFlags.NONE, refresh);
    ctx.connect(ctx.core, 'notify::g-name-owner', () => { apply([]); refresh(); });
    ctx.onBarChanged(layout);
    ctx.onCleanup(() => {
        cancel.cancel();
        lock.stop();
        bus.signal_unsubscribe(signal);
        close();
        apply([]);
        pop.unparent();
        if (gcId) {
            GLib.source_remove(gcId);
            gcId = 0;
        }
        if (staleBytes > 0) {
            staleBytes = 0;
            System.gc();
        }
    });
    refresh();
    return root;
}
