// The one way the shell changes between the light and the dark style. The Core
// first takes a copy of every screen, then the setting is written, and
// everything that follows it repaints below the copies, which fade out
// (workspace-core/src/stylefade.rs). A new accent color goes the same way.

const KEY = 'color-scheme';
// The Core answers within 60 ms. One that does not must not hold the switch.
const LIMIT_MS = 300;

function ask({ Gio }, method, args) {
    return new Promise(resolve => {
        Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1', method,
            args, null, Gio.DBusCallFlags.NO_AUTO_START, LIMIT_MS, null, (c, res) => {
                try {
                    c.call_finish(res);
                } catch (e) { /* another desktop, an older Core, or a locked session: no fade */ }
                resolve();
            });
    });
}

let turn = 0;
// What the Core was told and the setting does not say yet.
let told = null;
let answer = null;

/**
 * Set `color-scheme` of `settings` (org.gnome.desktop.interface) to `value`.
 * Resolves to false when the key is locked or the write failed, and to true
 * otherwise, also when a later call took over before this one wrote. `gi` has
 * Gio and GLib: the quick settings file that imports this must load in node.
 */
export async function switchStyle(gi, settings, value) {
    const before = settings.get_string(KEY);
    if (!settings.is_writable(KEY)) return before === value;
    const mine = ++turn;
    const dark = value === 'prefer-dark';
    if (dark !== (told ?? before === 'prefer-dark')) {
        told = dark;
        answer = ask(gi, 'SwitchStyle', new gi.GLib.Variant('(b)', [dark]));
    }
    if (told !== null) await answer;
    if (mine !== turn) return true;
    told = null;
    if (before === value || settings.set_string(KEY, value)) return true;
    ask(gi, 'SwitchStyle', new gi.GLib.Variant('(b)', [before === 'prefer-dark']));
    return false;
}

/** Resolves when a wallpaper that missed the fade of its style may show, with a fade of its own. */
export const fadeWallpaper = gi => ask(gi, 'FadeWallpaper', null);

let looks = 0;

/**
 * Change the accent color with the same fade. `write` saves it, and its result is
 * the result here. After several quick changes only the last one is written.
 */
export async function changeLook(gi, write) {
    const mine = ++looks;
    await ask(gi, 'FadeLook', null);
    return mine === looks ? write() : true;
}
