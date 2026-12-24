// mtime of a file to the microsecond, or null when absent: the race guard for
// the wallpaper's two config writers (the settings UI's `update`, the desktop
// menu's `appendBar`). Captured before the read and compared just before the
// write; a mismatch means another writer — the settings app, the bar's editor —
// landed in between, and writing would silently drop whatever it changed. Kept
// here rather than imported from the bar so the wallpaper does not depend on it
// (an update to the bar would otherwise restart the wallpaper too).
import Gio from 'gi://Gio';

export function fileMtime(path) {
    try {
        const info = Gio.File.new_for_path(path)
            .query_info('time::modified,time::modified-usec', Gio.FileQueryInfoFlags.NONE, null);
        return `${info.get_attribute_uint64('time::modified')}.${info.get_attribute_uint32('time::modified-usec')}`;
    } catch (e) {
        return null;
    }
}
