// Asking for a key combination: one press, with Workspace's own shortcuts held
// back while it waits.

import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';

import { checkShortcutLevel } from './shortcuts.js';

const SECONDS = 20;
const NAMES = { Above_Tab: 'Key above Tab', Print: 'Print Screen', space: 'Space' };

/** `Super+Page_Up` as people read it: "Super + Page Up". */
export const keyLabel = (key) => key.split('+')
    .map((k) => NAMES[k] ?? k.replace(/^XF86/, '').replaceAll('_', ' ')).join(' + ');

/**
 * The combination of a key press in the form of config.json, or null for a
 * modifier alone. `alone` allows any key without a modifier.
 */
function recordedKey(controller, sym, code, state, alone) {
    const M = Gdk.ModifierType;
    const mods = [];
    if (state & M.SUPER_MASK) mods.push('Super');
    if (state & M.CONTROL_MASK) mods.push('Ctrl');
    if (state & M.ALT_MASK) mods.push('Alt');
    const event = controller.get_current_event();
    if (event.is_modifier() && sym !== Gdk.KEY_ISO_Level3_Shift) return null;
    const [ok, base] = event.get_display().translate_key(code, 0, event.get_layout());
    const key = Gdk.keyval_name(ok ? base : sym);
    if (mods.includes('Ctrl') && mods.includes('Alt') && /^F([1-9]|1[0-2])$/.test(key))
        throw new Error('Ctrl + Alt and F1 through F12 switch virtual terminals. Choose another shortcut.');
    checkShortcutLevel(event.get_level(), sym === Gdk.KEY_ISO_Level3_Shift);
    if (!key || (!alone && !mods.length && key !== 'Print' && !/^F([1-9]|[12]\d|3[0-5])$/.test(key)))
        throw new Error('Hold Super, Ctrl or Alt and press another key.');
    if (state & M.SHIFT_MASK) mods.push('Shift');
    mods.push(code === 49 ? 'Above_Tab' : /^[a-z]$/.test(key) ? key.toUpperCase() : key);
    return mods.join('+');
}

/**
 * Wait for one key combination in `win`, which is on screen. `tick(seconds)` runs
 * once Workspace has handed the keyboard over, and then every second. `done(key,
 * problem)` runs once: with the combination, with null and a sentence about what
 * went wrong, or with null and null when the user left. Returns a function that
 * stops it without a word.
 */
export function recordKeys(win, { alone = false, tick, done }) {
    const surface = win.get_surface();
    const capture = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    let seconds = SECONDS;
    let timer = 0;
    let open = true;
    const show = () => { if (surface.shortcuts_inhibited) tick(seconds); };
    const stop = () => {
        if (!open) return;
        open = false;
        if (timer) GLib.source_remove(timer);
        win.disconnect(focusId);
        if (!surface.is_destroyed()) {
            surface.disconnect(inhibitId);
            surface.restore_system_shortcuts();
        }
        win.remove_controller(capture);
    };
    const finish = (key, problem = null) => {
        if (!open) return;
        stop();
        done(key, problem);
    };
    const focusId = win.connect('notify::is-active', () => { if (!win.is_active) finish(null); });
    const inhibitId = surface.connect('notify::shortcuts-inhibited', () => {
        if (surface.shortcuts_inhibited) show();
        else finish(null);
    });
    timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, () => {
        if (--seconds > 0) {
            show();
            return GLib.SOURCE_CONTINUE;
        }
        timer = 0;
        finish(null, 'Recording timed out. Try again.');
        return GLib.SOURCE_REMOVE;
    });
    capture.connect('key-pressed', (controller, sym, code, state) => {
        if (sym === Gdk.KEY_Escape) {
            finish(null);
            return true;
        }
        if (!surface.shortcuts_inhibited) return true;
        let key = null;
        let problem = null;
        try {
            key = recordedKey(controller, sym, code, state, alone);
        } catch (e) {
            problem = e.message;
        }
        if (key || problem) finish(key, problem);
        return true;
    });
    win.add_controller(capture);
    surface.inhibit_system_shortcuts(null);
    show();
    return stop;
}
