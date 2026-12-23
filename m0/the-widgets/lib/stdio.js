// What the programs of the kit share: stdin, stdout and a main loop.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import system from 'system';

// GLib 2.80 moved the types.
const Unix = await import('gi://GioUnix?version=2.0').then((m) => m.default, () => null);
// The streams leave the file open when they go. A closed 0 or 1 would be the next
// file opened, and a sandbox started with it would read its filter from a pipe.
export const stdin = () => (Unix ? new Unix.InputStream({ fd: 0, close_fd: false }) : new Gio.UnixInputStream({ fd: 0, close_fd: false }));
export const stdout = () => (Unix ? new Unix.OutputStream({ fd: 1, close_fd: false }) : new Gio.UnixOutputStream({ fd: 1, close_fd: false }));

/**
 * Run `main()` and end the program with the number it resolves to, or with 1 and
 * the message on stderr. A blocking loop would stop every await after the first.
 */
export function runMain(main) {
    const loop = new GLib.MainLoop(null, false);
    const end = (code) => {
        loop.quit();
        system.exit(code);
    };
    loop.runAsync();
    Promise.resolve().then(main).then((code) => end(code ?? 0), (e) => {
        printerr(e?.message ?? e);
        if (GLib.getenv('WIDGETS_DEBUG')) printerr(e?.stack);
        end(1);
    });
}
