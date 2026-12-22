// GTK unpacks every picture through a file in the temporary folder. /tmp can be
// on a drive that stops answering, and then a program waits inside that write
// with nothing on screen. This login's own folder is in memory.
import GLib from 'gi://GLib';

const runtime = GLib.getenv('XDG_RUNTIME_DIR');
if (runtime && !GLib.getenv('TMPDIR')) {
    const dir = GLib.build_filenamev([runtime, 'workspace-tmp']);
    if (GLib.mkdir_with_parents(dir, 0o700) === 0) {
        // GLib asks once and remembers. Programs started from here keep /tmp.
        GLib.setenv('TMPDIR', dir, true);
        GLib.get_tmp_dir();
        GLib.unsetenv('TMPDIR');
    }
}
