// Directory monitor filter shared by extensions that watch one or two files.
//
// A monitor made with Gio.FileMonitorFlags.WATCH_MOVES reports a rename inside the
// watched directory as ONE RENAMED event. `file` is the old name and `other` is the
// new one. Atomic writers (GLib.file_set_contents, Gio.File.replace_contents, most
// editors, the taskbar's writePins) write a temp file and rename it over the target,
// so the target's name only shows up in `other`. A filter that reads `file` alone
// never sees those writes.

import Gio from 'gi://Gio';

// CHANGED is left out on purpose. It fires mid-write, and an in-place write ends
// with CHANGES_DONE_HINT anyway (GIO sends a late one on backends without it).
const E = Gio.FileMonitorEvent;
const EVENTS = new Set([
    E.CHANGES_DONE_HINT,
    E.CREATED,
    E.DELETED,
    E.RENAMED,
    E.MOVED_IN,
    E.MOVED_OUT,
]);

/// Which of `names` (basenames) a 'changed' signal touched, as a list with no
/// repeats. Pass the signal's arguments straight through. An empty list means the
/// event can be ignored.
///
/// RENAMED counts for both sides: a temp file renamed onto `pins.json` is a write,
/// and `pins.json` renamed away is a delete.
export function touchedNames(names, file, other, event) {
    if (!EVENTS.has(event)) return [];
    const hit = [];
    for (const f of [file, other]) {
        const base = f && f.get_basename();
        if (base && names.includes(base) && !hit.includes(base)) hit.push(base);
    }
    return hit;
}
