// When an app the shell starts fails right away, the Core tells the user why
// (workspace-core/src/launchfail.rs). This is the half of that in the shell's own
// programs: what a started app prints goes to a small file in memory, and an app
// that ends early with an error is reported with that file's name. The Core keeps
// the files small and deletes them.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

/** An app that ends later than this after its launch did start. */
const EARLY_MS = 60_000;

let next = 0;

/**
 * A new file for what an app prints: { name, fd, close() }, or null. The caller
 * closes it once the app has it.
 */
export function newLog() {
    // Without a runtime folder the file would lie on the disk, where the Core never looks.
    const run = GLib.getenv('XDG_RUNTIME_DIR');
    if (!run) return null;
    try {
        const dir = GLib.build_filenamev([run, 'workspace-launch']);
        if (GLib.mkdir_with_parents(dir, 0o700) !== 0) return null;
        const name = `${new Gio.Credentials().get_unix_pid()}-${GLib.get_monotonic_time()}-${next++}.log`;
        const stream = Gio.File.new_for_path(GLib.build_filenamev([dir, name])).append_to(Gio.FileCreateFlags.PRIVATE, null);
        return { name, fd: stream.get_fd(), close: () => stream.close(null) };
    } catch (e) {
        return null; // its output is lost then, as it always was before
    }
}

/** Tell the Core. `failure` has the fields of Failure in launchfail.rs. */
export function reportFailure(failure, otherwise = () => {}) {
    try {
        Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1',
            'LaunchFailed', new GLib.Variant('(s)', [JSON.stringify(failure)]), null,
            Gio.DBusCallFlags.NO_AUTO_START, 5000, null, (c, r) => {
                try { c.call_finish(r); } catch { otherwise(); }
            });
    } catch {
        otherwise();
    }
}

/**
 * Watch the process `pid`, which nothing else reaps. `failed({ code, signal }, seconds)`
 * runs when it ends with an error within EARLY_MS.
 */
export function watchLaunch(pid, failed) {
    const since = GLib.get_monotonic_time();
    GLib.child_watch_add(GLib.PRIORITY_DEFAULT, pid, (p, status) => {
        GLib.spawn_close_pid(p);
        // A wait status: the signal in the low seven bits, the exit code above them.
        const signal = status & 0x7f;
        const code = signal ? 0 : (status >> 8) & 0xff;
        const seconds = (GLib.get_monotonic_time() - since) / 1e6;
        if ((signal || code) && seconds < EARLY_MS / 1000) failed({ code, signal }, seconds);
    });
}
