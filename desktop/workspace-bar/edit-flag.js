// Whether the layout is being edited: a file the wallpaper's edit mode owns
// (workspace-wallpaper/edit-mode.js). Every bar of this process shares one watch.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const FLAG = GLib.build_filenamev([GLib.get_user_runtime_dir(), 'workspace', 'edit-mode']);
const listeners = new Set();
let monitor = null;
let on = false;

export const inEditMode = () => GLib.file_test(FLAG, GLib.FileTest.EXISTS);

/** Calls `cb` when edit mode starts or ends. Returns a function that stops it. */
export function onEditMode(cb) {
    listeners.add(cb);
    if (!monitor) {
        on = inEditMode();
        try {
            GLib.mkdir_with_parents(GLib.path_get_dirname(FLAG), 0o700);
            monitor = Gio.File.new_for_path(FLAG).monitor_file(Gio.FileMonitorFlags.WATCH_MOVES, null);
            monitor.connect('changed', () => {
                if (inEditMode() === on) return;
                on = !on;
                for (const l of [...listeners]) l();
            });
        } catch (e) {
            logError(e, 'workspace-bar: cannot watch edit mode');
        }
    }
    return () => listeners.delete(cb);
}

/** Ends edit mode and keeps the changes. The wallpaper notices and tidies up. */
export function endEditMode() {
    try {
        Gio.File.new_for_path(FLAG).delete(null);
    } catch (e) {
        if (inEditMode()) logError(e, 'workspace-bar: could not end edit mode');
    }
}
