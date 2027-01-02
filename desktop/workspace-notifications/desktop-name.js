// The name an app's desktop file gives it, in the person's language.

import Gio from 'gi://Gio';

// GLib 2.80 moved DesktopAppInfo to GioUnix; older GLib has it in Gio only. Not with a
// top-level `await import`: the daemon's app.run() would then run inside a promise job,
// and no promise would ever settle.
let DesktopAppInfo;
try {
    DesktopAppInfo = imports.gi.GioUnix.DesktopAppInfo;
} catch (e) { /* no GioUnix */ }
DesktopAppInfo ??= Gio.DesktopAppInfo;

// `id` has no .desktop suffix and no slash (rules.js checks both). Null when there is no such file.
export function desktopName(id) {
    try {
        return DesktopAppInfo.new(`${id}.desktop`)?.get_name() || null;
    } catch (e) {
        return null;
    }
}
