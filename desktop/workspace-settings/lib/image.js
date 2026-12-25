import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const worker = Gio.File.new_for_uri(import.meta.url).get_parent().get_child('image-worker.js').get_path();

// One fixed-size RGBA frame per child. Closing the page must stop the
// decoder too, so cancel the process as well as the read. Without `maxDecode`
// one more byte says whether the picture was turned to height x width. With it the
// picture covers the frame, over the color `under`. `turn` turns it the way the camera
// says. The desktop shows a wallpaper as it is stored, so its previews do too.
export function imagePixels(path, width, height, cancellable, maxDecode = 0, { under = 0x1e1e22ff, turn = false } = {}) {
    return new Promise((resolve, reject) => {
        const cancelled = () => Object.assign(new Error('cancelled'), { cancelled: true });
        if (cancellable?.is_cancelled()) {
            reject(cancelled());
            return;
        }
        const launcher = new Gio.SubprocessLauncher({
            flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE,
        });
        // Settings preloads gtk4-layer-shell. The worker has no window, and
        // loading GTK there doubles the time for each picture.
        launcher.unsetenv('LD_PRELOAD');
        const proc = launcher.spawnv(
            ['/usr/bin/gjs', '-m', worker, path, ...[width, height, maxDecode, under, Number(turn)].map(String)]);
        const signal = cancellable?.connect(() => proc.force_exit());
        let timer = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, 15, () => {
            timer = 0;
            proc.force_exit();
            return GLib.SOURCE_REMOVE;
        });
        proc.communicate_async(null, null, (p, result) => {
            if (signal) cancellable.disconnect(signal);
            if (timer) GLib.source_remove(timer);
            try {
                const [, bytes] = p.communicate_finish(result);
                if (cancellable?.is_cancelled()) throw cancelled();
                if (!p.get_successful() || bytes.get_size() !== width * height * 4 + (maxDecode ? 0 : 1))
                    throw new Error('Could not decode image');
                resolve(bytes);
            } catch (e) {
                reject(e);
            }
        });
    });
}
