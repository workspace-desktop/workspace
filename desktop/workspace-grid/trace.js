// Startup timing marks for workspace-grid. With WORKSPACE_GRID_TRACE=1 in the
// environment each mark prints `grid-trace <label> <wall clock µs>` to stderr;
// otherwise mark() does nothing. grid.js imports this module first, so the
// first mark shows when gjs itself was ready.

import GLib from 'gi://GLib';
import System from 'system';

const on = !!GLib.getenv('WORKSPACE_GRID_TRACE');

export function mark(label) {
    if (on) printerr(`grid-trace ${label} ${GLib.get_real_time()}`);
}

export const tracing = on;

mark('gjs-ready');

// Also with WORKSPACE_GRID_TRACE: SIGUSR1 runs a full GC and writes the JS
// heap numbers to $XDG_CACHE_HOME/workspace/grid-meminfo-<pid>.txt, for
// splitting the process's memory into JS heap and the rest.
// GLib 2.84 and older have this function only in GLib.
const onSignal = on ? await import('gi://GLibUnix').then((m) => m.default.signal_add).catch(() => null)
    ?? GLib.unix_signal_add : null;
if (on) {
    const SIGUSR1 = 10;
    onSignal(GLib.PRIORITY_DEFAULT, SIGUSR1, () => {
        System.gc();
        const dir = GLib.build_filenamev([GLib.get_user_cache_dir(), 'workspace']);
        GLib.mkdir_with_parents(dir, 0o700);
        const pid = GLib.file_read_link('/proc/self');
        System.dumpMemoryInfo(GLib.build_filenamev([dir, `grid-meminfo-${pid}.txt`]));
        mark('meminfo-written');
        return GLib.SOURCE_CONTINUE;
    });
}

// Also with WORKSPACE_GRID_TRACE: run `fn` on SIGUSR2 (the grid turns a page,
// for timing the frames of the page slide).
export function onTraceSignal(fn) {
    if (!on) return;
    const SIGUSR2 = 12;
    onSignal(GLib.PRIORITY_DEFAULT, SIGUSR2, () => {
        fn();
        return GLib.SOURCE_CONTINUE;
    });
}

// Also with WORKSPACE_GRID_TRACE, when WORKSPACE_GRID_SHOT_DIR names a folder:
// save what `widget` draws now as <name>.png there, rendered by the window's
// own renderer. Compares the first frame of an open with a later one.
export function shotWidget(Gtk, widget, name) {
    const dir = GLib.getenv('WORKSPACE_GRID_SHOT_DIR');
    if (!on || !dir) return;
    try {
        const snap = Gtk.Snapshot.new();
        Gtk.WidgetPaintable.new(widget).snapshot(snap, widget.get_width(), widget.get_height());
        const node = snap.to_node();
        if (!node) return;
        const texture = widget.get_native().get_renderer().render_texture(node, null);
        const saved = texture.save_to_png(GLib.build_filenamev([dir, `${name}.png`]));
        mark(saved ? `shot-${name}` : `no-shot-${name}`);
    } catch (e) {
        logError(e, 'grid-trace: could not save a shot');
    }
}
