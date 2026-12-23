import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { imagePixels } from './image.js';
import { runCmd } from './widgets.js';

export const PYTHON = '/usr/bin/python3';
const COPY_AVATAR = Gio.File.new_for_uri(import.meta.url).get_parent().get_child('copy-avatar.py').get_path();
const MAX_BYTES = 1024 * 1024;
const MAX_DIMENSION = 2048;

function queryRegularImage(source, cancellable) {
    return new Promise((resolve, reject) => {
        Gio.File.new_for_path(source).query_info_async(
            'standard::type,standard::size',
            Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS,
            GLib.PRIORITY_DEFAULT,
            cancellable,
            (file, result) => {
                try {
                    const info = file.query_info_finish(result);
                    if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > MAX_BYTES)
                        reject(new Error('Could not read the avatar'));
                    else resolve();
                } catch (error) {
                    reject(error);
                }
            },
        );
    });
}

function fileInfoAsync(imagePath, cancellable) {
    return new Promise((resolve, reject) => {
        GdkPixbuf.Pixbuf.get_file_info_async(imagePath, cancellable, (_obj, result) => {
            try { resolve(GdkPixbuf.Pixbuf.get_file_info_finish(result)); }
            catch (error) { reject(error); }
        });
    });
}

async function withAvatar(source, size, use, cancellable = null) {
    if (!GLib.path_is_absolute(source)) throw new Error('Expected a local image');
    // Pre-check with lstat on a worker thread so missing default icons,
    // symlinks, directories, and oversized files fail without spawning Python.
    // copy-avatar.py still enforces O_NOFOLLOW | O_NONBLOCK and fstat on open.
    await queryRegularImage(source, cancellable);
    if (cancellable?.is_cancelled()) throw new Error('Avatar load cancelled');
    const directory = GLib.dir_make_tmp('workspace-avatar-XXXXXX');
    const imagePath = GLib.build_filenamev([directory, 'source']);
    const png = GLib.build_filenamev([directory, 'avatar.png']);
    try {
        const result = await runCmd([PYTHON, '-I', COPY_AVATAR, source, imagePath], { timeoutMs: 3000 });
        if (cancellable?.is_cancelled()) throw new Error('Avatar load cancelled');
        if (!result.ok) throw new Error('Could not read the avatar');
        const [format, width, height] = await fileInfoAsync(imagePath, cancellable);
        if (!['png', 'jpeg'].includes(format?.get_name()) || width < 1 || height < 1
            || width > MAX_DIMENSION || height > MAX_DIMENSION)
            throw new Error('Unsupported avatar format or dimensions');
        const scale = Math.min(1, size / Math.max(width, height));
        const w = Math.max(1, Math.round(width * scale));
        const h = Math.max(1, Math.round(height * scale));
        const pixels = await imagePixels(imagePath, w, h, cancellable);
        const [across, down] = pixels.get_data()[w * h * 4] ? [h, w] : [w, h];
        const image = GdkPixbuf.Pixbuf.new_from_bytes(pixels, GdkPixbuf.Colorspace.RGB, true, 8, across, down, across * 4);
        if (cancellable?.is_cancelled()) throw new Error('Avatar load cancelled');
        return await use(image, png);
    } finally {
        GLib.unlink(png);
        GLib.unlink(imagePath);
        GLib.rmdir(directory);
    }
}

export function loadAvatar(path, cancellable = null) {
    return withAvatar(path, 64, (image) => image, cancellable);
}

export function withNormalizedAvatar(path, use, cancellable = null) {
    return withAvatar(path, 256, (image, png) => {
        image.savev(png, 'png', [], []);
        if (GLib.chmod(png, 0o600) !== 0) throw new Error('Could not protect the normalized avatar');
        return use(png);
    }, cancellable);
}
