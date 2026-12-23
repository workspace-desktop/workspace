// Picture pixels and long texts from the pipes are held outside the JavaScript
// heap, or are copied often, and nothing starts a collection for them. Without
// one, each new set adds its memory to the last. One collection at an idle moment
// serves everything dropped since.
import GLib from 'gi://GLib';
import System from 'system';

let collecting = 0;

/** Collect the JavaScript heap once the main loop is idle. */
export function collectLater() {
    if (collecting) return;
    collecting = GLib.idle_add(GLib.PRIORITY_LOW, () => {
        collecting = 0;
        System.gc();
        return GLib.SOURCE_REMOVE;
    });
}
