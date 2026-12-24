import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

const noLinks = Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS;
export function folder(config = false) {
    const base = config ? GLib.get_user_config_dir() : GLib.get_user_cache_dir();
    const path = GLib.build_filenamev([base, 'workspace', 'magic-cursor']);
    if (!GLib.path_is_absolute(path) || GLib.mkdir_with_parents(path, 0o700)) throw Error('Cannot create folder');
    const info = Gio.File.new_for_path(path).query_info('standard::type,unix::uid,unix::mode', noLinks, null);
    if (info.get_file_type() !== Gio.FileType.DIRECTORY ||
        info.get_attribute_uint32('unix::uid') !== new Gio.Credentials().get_unix_user() ||
        (info.get_attribute_uint32('unix::mode') & 0o777) !== 0o700) throw Error('Expected a private folder');
    return path;
}

export function readJson(name, config = false) {
    try {
        const path = folder(config) + '/' + name;
        const info = Gio.File.new_for_path(path).query_info('standard::type,standard::size', noLinks, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > 1048576) return null;
        return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(GLib.file_get_contents(path)[1]));
    } catch { return null; }
}

export function writeJson(name, value, config = false) {
    const path = folder(config) + '/' + name;
    if (config) {
        GLib.file_set_contents_full(path, JSON.stringify(value), GLib.FileSetContentsFlags.CONSISTENT, 0o600);
        return;
    }
    // The thread list is disposable. Avoid a disk sync on every project reply.
    const tmp = path + '.' + GLib.uuid_string_random();
    GLib.file_set_contents_full(tmp, JSON.stringify(value), GLib.FileSetContentsFlags.NONE, 0o600);
    try {
        Gio.File.new_for_path(tmp).move(Gio.File.new_for_path(path), Gio.FileCopyFlags.OVERWRITE, null, null);
    } catch (e) {
        GLib.unlink(tmp);
        throw e;
    }
}

export function prunePictures(keep = 12) {
    const dir = Gio.File.new_for_path(folder());
    const files = dir.enumerate_children('standard::name,standard::type,time::modified', noLinks, null);
    const pictures = [];
    try {
        for (let f; (f = files.next_file(null));) {
            if (f.get_file_type() === Gio.FileType.REGULAR && /^crop-[a-f0-9-]{36}\.png$/.test(f.get_name()))
                pictures.push([f.get_attribute_uint64('time::modified'), f.get_name()]);
        }
    } finally { files.close(null); }
    pictures.sort(([a], [b]) => b - a);
    const cutoff = Date.now() / 1000 - 7 * 86400;
    pictures.forEach(([time, name], i) => {
        if (i >= keep || time < cutoff) dir.get_child(name).delete(null);
    });
}

export function savePicture(texture) {
    const bytes = texture.save_to_png_bytes();
    if (bytes.get_size() > 12 * 1024 * 1024) throw Error('Picture too large');
    prunePictures(11);
    const path = folder() + '/crop-' + GLib.uuid_string_random() + '.png';
    GLib.file_set_contents_full(path, bytes.get_data(), GLib.FileSetContentsFlags.NONE, 0o600);
    return path;
}

// Preserve the original bytes, even for invalid UTF-8. Never replace a
// previous recovery copy or follow a link at the destination.
export function preserveBroken(name) {
    const dir = Gio.File.new_for_path(folder(true));
    const file = dir.get_child(name);
    if (!file.query_exists(null)) return '';
    const info = file.query_info('standard::type', noLinks, null);
    if (info.get_file_type() !== Gio.FileType.REGULAR) throw Error('Expected a file');
    let backup = name + '.broken';
    if (dir.get_child(backup).query_exists(null)) backup += '-' + GLib.uuid_string_random();
    file.copy(dir.get_child(backup), Gio.FileCopyFlags.NOFOLLOW_SYMLINKS, null, null);
    return backup;
}
