// "X did not start": the window behind the notification's button. It shows what the
// app printed, so nobody has to open a terminal to find out.

import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import system from 'system';
import { showLaunchError } from './launch-dialog.js';

const AGAIN = 10; // launchfail.rs

// GLib 2.80 moved this to GioUnix.
const UnixInputStream = (await import('gi://GioUnix').catch(() => null))?.default.InputStream ?? Gio.UnixInputStream;

function readText() {
    const stdin = new UnixInputStream({ fd: 0, close_fd: false });
    const out = Gio.MemoryOutputStream.new_resizable();
    out.splice(stdin, Gio.OutputStreamSpliceFlags.CLOSE_TARGET, null);
    return JSON.parse(new TextDecoder().decode(out.steal_as_bytes().toArray()));
}

const text = { name: 'The app', how: '', output: '', command: '', again: false, ...readText() };
let code = 0;
const app = new Gtk.Application({ application_id: 'org.workspacedesktop.LaunchError', flags: Gio.ApplicationFlags.NON_UNIQUE });

app.connect('activate', () => showLaunchError(app, text, () => { code = AGAIN; }));

await app.runAsync([]);
system.exit(code);
