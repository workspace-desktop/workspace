// The recording's stop control: a small red pill at the top right of the primary
// screen with the time and a stop button. It takes no keyboard focus, and the Core
// leaves it out of the video (is_shot_surface).
//
// Usually it runs in a process of its own (rec-indicator.js, which the Core starts
// with the recording), so the screenshot tool, a much bigger process, can exit while
// it records. shot.js shows it itself when the Core could not start that process.
// Gtk and the layer-shell module come in as arguments, so the tests can load the
// rest without a display.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

/** Owned while the stop control is on screen, so that notifications keep out of its corner. */
export const INDICATOR_NAME = 'org.workspacedesktop.RecordingIndicator';
const INDICATOR_PATH = '/org/workspacedesktop/RecordingIndicator';
const INDICATOR_IFACE = 'org.workspacedesktop.RecordingIndicator1';
/** Bottom: how far the stop control reaches down from the corner. Large text makes it taller. */
const INDICATOR_XML = `<node><interface name="${INDICATOR_IFACE}">
    <property name="Bottom" type="u" access="read"/></interface></node>`;
/** Nobody gets to push the notifications further down than this. Any program can take the name. */
const MAX_BOTTOM = 200;
const TOP_MARGIN = 10;

/** How often the stop control asks the Core whether the recording still runs. */
const POLL_MS = 1000;

export const INDICATOR_CSS = `
    window.workspace-shot-rec { background: none; }
    .shot-rec-pill { background: rgba(28, 28, 34, 0.94); border-radius: 99px;
                   padding: 4px 4px 4px 12px; border: 1px solid rgba(255, 255, 255, 0.09); }
    .shot-rec-dot { min-width: 10px; min-height: 10px; border-radius: 99px; background: #e01b24; }
    .shot-rec-time { color: #eceaf0; font-feature-settings: "tnum"; font-weight: 600; }
    .shot-rec-stop { min-width: 28px; min-height: 28px; padding: 2px; border-radius: 99px;
                   background: #e01b24; color: #ffffff; border: none; box-shadow: none; }
    .shot-rec-stop:hover { background: #f02b34; }
`;

/** m:ss of `ms`. */
export function recClock(ms) {
    const t = Math.max(0, Math.floor(ms / 1000));
    return `${Math.floor(t / 60)}:${String(t % 60).padStart(2, '0')}`;
}

/**
 * The milliseconds a REC_STATE reply says the recording has run ("recording <ms>",
 * the OK taken off), or null when it says anything else: "idle", or a reply that
 * makes no sense, which counts as over too.
 */
export function parseRecState(reply) {
    const m = /^recording (\d+)$/.exec(reply ?? '');
    return m ? Number(m[1]) : null;
}

/**
 * Build the stop control's window, hidden. `monitor` pins it to a screen; without
 * one the Core puts it on the primary. `onStop` runs for the stop button and for a
 * close request. Returns { win, time } (time: the label to update).
 */
export function buildIndicator({ Gtk, LayerShell, app = null, monitor = null, onStop }) {
    const win = new Gtk.Window({ title: 'Recording', decorated: false });
    if (app) win.set_application(app);
    win.add_css_class('workspace-shot-rec');
    if (LayerShell) {
        LayerShell.init_for_window(win);
        LayerShell.set_namespace(win, 'workspace-shot');
        LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
        LayerShell.set_anchor(win, LayerShell.Edge.TOP, true);
        LayerShell.set_anchor(win, LayerShell.Edge.RIGHT, true);
        LayerShell.set_margin(win, LayerShell.Edge.TOP, TOP_MARGIN);
        LayerShell.set_margin(win, LayerShell.Edge.RIGHT, 10);
        LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.NONE);
        if (monitor) LayerShell.set_monitor(win, monitor);
    }
    const box = new Gtk.Box({ spacing: 8, valign: Gtk.Align.CENTER });
    box.add_css_class('shot-rec-pill');
    const dot = new Gtk.Box({ valign: Gtk.Align.CENTER });
    dot.add_css_class('shot-rec-dot');
    box.append(dot);
    const time = new Gtk.Label({ label: '0:00' });
    time.add_css_class('shot-rec-time');
    box.append(time);
    const stop = new Gtk.Button({ icon_name: 'media-playback-stop-symbolic' });
    stop.add_css_class('shot-rec-stop');
    stop.set_tooltip_text('Stop recording (screenshot key)');
    stop.update_property([Gtk.AccessibleProperty.LABEL], ['Stop recording']);
    stop.connect('clicked', () => onStop());
    box.append(stop);
    win.set_child(box);
    win.connect('close-request', () => {
        onStop();
        return true;
    });
    // Its screen can go while another one is recorded. The Core then has nowhere to
    // show it, so it opens again, on what is the primary screen by then.
    const screens = win.get_display().get_monitors();
    let moving = 0;
    const moved = screens.connect('items-changed', () => {
        if (moving) return;
        moving = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
            moving = 0;
            if (!win.get_visible() || !screens.get_n_items()) return GLib.SOURCE_REMOVE;
            win.set_visible(false);
            if (monitor && !monitor.is_valid()) LayerShell?.set_monitor(win, null);
            win.present();
            return GLib.SOURCE_REMOVE;
        });
    });
    const bottom = () => TOP_MARGIN + box.measure(Gtk.Orientation.VERTICAL, -1)[1];
    const shared = Gio.DBusExportedObject.wrapJSObject(INDICATOR_XML, { get Bottom() { return bottom(); } });
    let owned = 0;
    win.connect('realize', () => win.get_surface()?.connect('notify::height', () => {
        if (owned) shared.emit_property_changed('Bottom', new GLib.Variant('u', bottom()));
    }));
    win.connect('map', () => {
        if (owned) return;
        shared.export(Gio.DBus.session, INDICATOR_PATH);
        owned = Gio.bus_own_name(Gio.BusType.SESSION, INDICATOR_NAME, Gio.BusNameOwnerFlags.NONE, null, null, null);
    });
    win.connect('unmap', () => {
        if (!owned) return;
        Gio.bus_unown_name(owned);
        shared.unexport();
        owned = 0;
    });
    win.connect('destroy', () => {
        screens.disconnect(moved);
        if (moving) GLib.source_remove(moving);
    });
    return { win, time };
}

/** Its own handlers don't keep a proxy: the engine would clean it up, and nobody would hear the control. */
const watched = new Set();

/** Call `then` with how far down the stop control reaches, and with 0 when it goes. */
export function watchIndicator(then) {
    Gio.DBusProxy.new_for_bus(Gio.BusType.SESSION, Gio.DBusProxyFlags.DO_NOT_AUTO_START, null,
        INDICATOR_NAME, INDICATOR_PATH, INDICATOR_IFACE, null, (_source, result) => {
            const proxy = Gio.DBusProxy.new_for_bus_finish(result);
            const tell = () => {
                const bottom = proxy.g_name_owner ? proxy.get_cached_property('Bottom')?.deepUnpack() : 0;
                then(Math.min(Number(bottom) || 0, MAX_BOTTOM));
            };
            watched.add(proxy);
            proxy.connect('notify::g-name-owner', tell);
            proxy.connect('g-properties-changed', tell);
            tell();
        });
}

/**
 * Ask the Core every `intervalMs` how long the recording has run, with
 * `request(line, cb)` (cb(reply, err), one request at a time). onTime(ms) while it
 * runs; onEnd(err) once, when the Core says it is over or the channel fails. The
 * returned stop() ends the polling without calling onEnd.
 */
export function watchRecording({ request, onTime, onEnd, intervalMs = POLL_MS }) {
    let id = 0;
    let over = false;
    const end = (err) => {
        if (over) return;
        over = true;
        if (id) GLib.source_remove(id);
        id = 0;
        onEnd(err);
    };
    id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, intervalMs, () => {
        request('REC_STATE', (reply, err) => {
            if (over) return;
            const ms = err ? null : parseRecState(reply);
            if (ms === null) end(err ?? null);
            else onTime(ms);
        });
        return over ? GLib.SOURCE_REMOVE : GLib.SOURCE_CONTINUE;
    });
    return {
        stop: () => {
            over = true;
            if (id) GLib.source_remove(id);
            id = 0;
        },
    };
}
