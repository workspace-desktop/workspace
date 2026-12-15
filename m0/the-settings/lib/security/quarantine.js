// The quarantine folder: files the user moved away from where a scan found them.
// A file in it keeps its content, loses its permission to run, and can go back.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { diskAway, QUARANTINE_DIR, writeJson } from './scan.js';

const OCCUPIED = 'There is already a file with this name in the old place.';
const occupied = (path) => GLib.file_test(path, GLib.FileTest.EXISTS) || GLib.file_test(path, GLib.FileTest.IS_SYMLINK);
const at = (name) => GLib.build_filenamev([QUARANTINE_DIR, name]);
const NOFOLLOW = Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS;

const move = (from, to) => new Promise((resolve, reject) => {
    Gio.File.new_for_path(from).move_async(Gio.File.new_for_path(to),
        Gio.FileCopyFlags.NOFOLLOW_SYMLINKS, GLib.PRIORITY_DEFAULT, null, null, (f, res) => {
            try { resolve(f.move_finish(res)); } catch (e) { reject(e); }
        });
});

const regularFile = (path) => Gio.File.new_for_path(path)
    .query_info('standard::type,unix::mode,unix::nlink,id::file', NOFOLLOW, null);

// GIO checks for a file in the way before it renames, so a file saved in between would
// be lost. mv lets the kernel refuse.
const renameNew = (from, to) => new Promise((resolve, reject) => {
    Gio.Subprocess.new(['mv', '--no-clobber', '--no-target-directory', '--', from, to], Gio.SubprocessFlags.STDERR_SILENCE)
        .wait_async(null, (mv) => {
            // Some versions of mv also report success when they leave the file alone.
            if (mv.get_successful() && !GLib.file_test(from, GLib.FileTest.EXISTS) && occupied(to)) resolve();
            else reject(new Error(occupied(to) ? OCCUPIED : 'Settings could not restore the file. It is still in quarantine.'));
        });
});

const openFolder = (path) => {
    const fd = GLib.open(`${GLib.path_get_dirname(path)}/.`, 0, 0);
    if (fd < 0) throw new Error('Settings could not open the original folder. If it is gone, create it again first.');
    return fd;
};

/** Move one find into the quarantine folder. Rejects when the file cannot be moved. */
export async function quarantine(find) {
    const { path, virus } = find;
    const fd = openFolder(path);
    try {
        // Everything goes through the open folder. A link that replaces it after the
        // scan could otherwise move a file that nobody reported.
        const folder = GLib.file_read_link(`/proc/self/fd/${fd}`);
        if ((find.folder && find.folder !== folder) || diskAway(find))
            throw new Error('The folder has changed since the scan. Scan it again first.');
        const source = `/proc/self/fd/${fd}/${GLib.path_get_basename(path)}`;
        const info = regularFile(source);
        if (info.get_file_type() !== Gio.FileType.REGULAR) throw new Error('This is not a normal file any more.');
        if (info.get_attribute_uint32('unix::nlink') > 1)
            throw new Error('This file has more than one name, so moving it would not close it off. It stays where it is.');
        await store(source, info, { path, folder, virus });
    } finally { GLib.close(fd); }
}

async function store(source, info, note) {
    GLib.mkdir_with_parents(QUARANTINE_DIR, 0o700);
    if (GLib.chmod(QUARANTINE_DIR, 0o700) !== 0)
        throw new Error('Settings could not make the quarantine folder private.');
    const id = GLib.uuid_string_random();
    const mode = info.get_attribute_uint32('unix::mode') & 0o777;
    // The note about where the file came from is written first: a moved file without
    // it could not go back.
    writeJson(at(`${id}.json`), { ...note, mode, moved: Math.floor(Date.now() / 1000) });
    const stored = at(`${id}.file`);
    try {
        await move(source, stored);
    } catch (e) {
        // A move across file systems can copy the file but fail to remove the original.
        // For local files GIO builds the file ID from the device and inode.
        const original = info.get_attribute_string('id::file');
        try {
            if (original && regularFile(source).get_attribute_string('id::file') === original) GLib.unlink(stored);
        } catch { /* Keep the copy if we cannot check the original. */ }
        try {
            regularFile(stored);
            GLib.chmod(stored, 0o400);
        } catch (error) {
            if (error.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)) GLib.unlink(at(`${id}.json`));
        }
        throw e;
    }
    if (GLib.chmod(stored, 0o400) !== 0) {
        await move(stored, source);
        GLib.unlink(at(`${id}.json`));
        throw new Error('Settings could not change the file permissions. The file is back in its original folder.');
    }
}

/** The files in quarantine, newest first. */
export function listQuarantine() {
    const out = [];
    let dir;
    try { dir = GLib.Dir.open(QUARANTINE_DIR, 0); } catch (e) { return out; }
    for (let name = dir.read_name(); name !== null; name = dir.read_name()) {
        const id = /^([0-9a-f-]{36})\.json$/.exec(name)?.[1];
        if (!id || !GLib.file_test(at(`${id}.file`), GLib.FileTest.IS_REGULAR)) continue;
        try {
            const d = JSON.parse(new TextDecoder().decode(GLib.file_get_contents(at(name))[1]));
            if (typeof d.path !== 'string' || !GLib.path_is_absolute(d.path)) continue;
            out.push({ id, path: d.path, folder: d.folder ?? GLib.path_get_dirname(d.path),
                virus: `${d.virus || ''}`, mode: Number(d.mode) & 0o777, moved: Number(d.moved) || 0 });
        } catch (e) { /* an unreadable note: the file stays, it is only not listed */ }
    }
    dir.close();
    return out.sort((a, b) => b.moved - a.moved);
}

/** Put a file back where it was. Never replaces a file that is there now. */
export async function putBack({ id, path, folder, mode }) {
    const fd = openFolder(path);
    // With the process number, because mv opens this path too.
    const dir = `/proc/${new Gio.Credentials().get_unix_pid()}/fd/${fd}`;
    const target = `${dir}/${GLib.path_get_basename(path)}`;
    let temp;
    try {
        if (GLib.file_read_link(dir) !== folder)
            throw new Error('The original folder has changed. The file is still in quarantine.');
        if (occupied(target)) throw new Error(OCCUPIED);
        temp = `${dir}/.workspace-${GLib.uuid_string_random()}`;
        await new Promise((resolve, reject) => {
            Gio.File.new_for_path(at(`${id}.file`)).copy_async(Gio.File.new_for_path(temp),
                Gio.FileCopyFlags.NOFOLLOW_SYMLINKS, GLib.PRIORITY_DEFAULT, null, null, (f, res) => {
                    try { resolve(f.copy_finish(res)); } catch (e) {
                        if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.EXISTS)) temp = null;
                        reject(new Error('Settings could not write to the original folder. The file is still in quarantine.'));
                    }
                });
        });
        if (GLib.chmod(temp, mode) !== 0)
            throw new Error('Settings could not restore the file permissions. The file is still in quarantine.');
        await renameNew(temp, target);
        temp = null;
        try { deleteForGood({ id }); } catch {
            throw new Error('The file is back in its old place, but the copy in quarantine could not be deleted.');
        }
    } finally {
        if (temp) GLib.unlink(temp);
        GLib.close(fd);
    }
}

/** Delete a quarantined file for good. Only after the user confirmed it. */
export function deleteForGood({ id }) {
    if (GLib.unlink(at(`${id}.file`)) !== 0) throw new Error('The file could not be deleted.');
    GLib.unlink(at(`${id}.json`));
}
