// Where a screenshot goes: the `screenshots` section of config.json, the checks a
// folder must pass, the save itself and the text of the notice that follows.
// workspace-shot and the Settings page both use it, so they agree on the defaults and
// on what counts as a usable folder. GLib and Gio only: importing it starts
// nothing. CONFIG.md "Screenshots (`screenshots`)" documents the keys.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { resolveConfigPath } from '../workspace-theme/config-path.js';

/** The default folder: the XDG pictures folder (localised by xdg-user-dirs), then Screenshots. */
export function defaultFolder() {
    const pictures = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_PICTURES) ||
        GLib.build_filenamev([GLib.get_home_dir(), 'Pictures']);
    return GLib.build_filenamev([pictures, 'Screenshots']);
}

// Longer than any real folder path; a value past it is a mistake, not a folder.
const MAX_FOLDER_LENGTH = 4096;

/**
 * A `folder` value as an absolute, normalised path, or null for "the default".
 * Accepts an absolute path or one starting with ~/. Anything else (a relative
 * path, a non-string, a NUL byte) is null, so a bad value falls back to the
 * default instead of saving relative to wherever the tool was started. The
 * normalising resolves . and .. by name, so "~/x/../../../etc" is /etc and
 * fails the ownership check.
 */
export function expandFolder(value, home = GLib.get_home_dir()) {
    if (typeof value !== 'string') return null;
    let p = value.trim();
    if (!p || p.length > MAX_FOLDER_LENGTH || p.includes('\0')) return null;
    if (p === '~') p = home;
    else if (p.startsWith('~/')) p = `${home}${p.slice(1)}`;
    if (!GLib.path_is_absolute(p)) return null;
    return Gio.File.new_for_path(p).get_path();
}

/**
 * The screenshot options in a parsed config document:
 * { clipboard, save, folder }, where folder is an absolute path or null for the
 * default. Both switches default to on. Both off (only a hand edit can do that,
 * Settings refuses it) keeps saving, so a shot is never thrown away.
 */
export function shotOptions(doc) {
    const plain = (v) => v && typeof v === 'object' && !Array.isArray(v);
    const sec = plain(doc) && plain(doc.screenshots) ? doc.screenshots : {};
    const clipboard = sec.copyToClipboard !== false;
    let save = sec.saveToFolder !== false;
    if (!clipboard && !save) save = true;
    return { clipboard, save, folder: expandFolder(sec.folder) };
}

/** shotOptions of the config in use, read now (the defaults when there is none or it does not parse). */
export function readShotOptions(path = resolveConfigPath()) {
    if (!path) return shotOptions({});
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return shotOptions(ok ? JSON.parse(new TextDecoder().decode(bytes)) : {});
    } catch (e) {
        return shotOptions({});
    }
}

// The user this process runs as.
const myUid = () => new Gio.Credentials().get_unix_user();

/**
 * Why `path` cannot take screenshots, or null when it can. The folder may be a
 * symlink to a folder (a ~/Pictures on another disk is common); the checks
 * apply to what it points at:
 * - 'missing': nothing there.
 * - 'not-a-folder': a file or something else that is not a directory.
 * - 'not-yours': owned by another user, who could swap the files in it.
 * - 'open-to-all': writable by every user on the machine.
 * - 'unreadable': it could not be looked at.
 */
export function folderProblem(path, uid = myUid()) {
    let info;
    try {
        info = Gio.File.new_for_path(path).query_info(
            'standard::type,unix::uid,unix::mode', Gio.FileQueryInfoFlags.NONE, null);
    } catch (e) {
        return e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND) ? 'missing' : 'unreadable';
    }
    if (info.get_file_type() !== Gio.FileType.DIRECTORY) return 'not-a-folder';
    if (info.get_attribute_uint32('unix::uid') !== uid) return 'not-yours';
    if (info.get_attribute_uint32('unix::mode') & 0o002) return 'open-to-all';
    return null;
}

/** folderProblem as the end of a sentence that starts with the folder's name. */
export function problemText(problem) {
    switch (problem) {
    case 'missing': return 'does not exist';
    case 'not-a-folder': return 'is not a folder';
    case 'not-yours': return 'belongs to another user';
    case 'open-to-all': return 'can be changed by every user';
    default: return 'cannot be read';
    }
}

/**
 * The folder a screenshot goes to right now: { dir, fallback }. A chosen folder
 * that passes folderProblem is used as is; one that does not is never created,
 * and the default takes its place with fallback = { folder, problem } so the
 * notice can say why. The default folder is created when it is missing. Throws
 * when the default cannot be used either.
 */
export function saveTarget(options, { defaultDir = defaultFolder(), uid = myUid() } = {}) {
    let fallback = null;
    if (options.folder && options.folder !== defaultDir) {
        const problem = folderProblem(options.folder, uid);
        if (!problem) return { dir: options.folder, fallback: null };
        fallback = { folder: options.folder, problem };
    }
    if (folderProblem(defaultDir, uid) === 'missing') GLib.mkdir_with_parents(defaultDir, 0o755);
    const problem = folderProblem(defaultDir, uid);
    if (problem) throw new Error(`${defaultDir} ${problemText(problem)}`);
    return { dir: defaultDir, fallback };
}

// Names tried after `<base>.png` is taken: `<base>-2.png` and on.
const MAX_NAME_TRIES = 100;

/**
 * Copy the PNG at `source` into `dir` as `<base>.png` and return the path it got.
 * The bytes go to a new hidden file first, created with O_EXCL (Gio's create), so
 * the write never follows or reuses a name somebody else put there, symlinks
 * included. Once complete, it is renamed within the folder, so nobody sees a
 * half-written file under the real name, and never over an existing file. The
 * source stays; the caller deletes it.
 */
export function saveInto(dir, source, base) {
    const folder = Gio.File.new_for_path(dir);
    const tmp = folder.get_child(`.${base}.${GLib.uuid_string_random()}.part`);
    const out = tmp.create(Gio.FileCreateFlags.NONE, null);
    const dropTmp = () => {
        try {
            tmp.delete(null);
        } catch (e) { /* already gone */ }
    };
    try {
        out.splice(Gio.File.new_for_path(source).read(null),
            Gio.OutputStreamSpliceFlags.CLOSE_SOURCE | Gio.OutputStreamSpliceFlags.CLOSE_TARGET, null);
    } catch (e) {
        try {
            out.close(null);
        } catch (e2) { /* closed by the failed splice */ }
        dropTmp();
        throw e;
    }
    for (let i = 1; i <= MAX_NAME_TRIES; i++) {
        const dest = folder.get_child(i === 1 ? `${base}.png` : `${base}-${i}.png`);
        try {
            tmp.move(dest, Gio.FileCopyFlags.NOFOLLOW_SYMLINKS, null, null);
            return dest.get_path();
        } catch (e) {
            if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.EXISTS)) continue;
            dropTmp();
            throw e;
        }
    }
    dropTmp();
    throw new Error(`every name for ${base}.png in ${dir} is taken`);
}

/** `path` with the home folder written as ~, for messages. */
export function displayPath(path, home = GLib.get_home_dir()) {
    if (path === home) return '~';
    return path.startsWith(`${home}/`) ? `~${path.slice(home.length)}` : path;
}

/**
 * The notification after a shot: { summary, body }.
 * - saved: the path the file got, or null.
 * - copied: whether it is on the clipboard.
 * - fallback: saveTarget's fallback, or null.
 * - error: why saving failed, or null.
 */
export function captureNotice({ saved = null, copied = false, fallback = null, error = null, home } = {}) {
    const show = (p) => displayPath(p, home);
    const parts = [];
    if (fallback && saved) {
        // The folder, not the file: a toast has room for three lines, and a click
        // opens the file.
        const dir = show(GLib.path_get_dirname(saved));
        parts.push(`${show(fallback.folder)} ${problemText(fallback.problem)}.`);
        parts.push(copied ? `Saved to ${dir} instead and copied to the clipboard.` : `Saved to ${dir} instead.`);
        return { summary: 'Screenshot captured', body: parts.join(' ') };
    }
    if (error) {
        parts.push(`Could not save it: ${error}.`);
        parts.push(copied ? 'It is on the clipboard.' : 'Nothing was kept.');
        return { summary: copied ? 'Screenshot copied, not saved' : 'Screenshot failed', body: parts.join(' ') };
    }
    if (saved && copied) parts.push(`Saved to ${show(saved)} and copied to the clipboard.`);
    else if (saved) parts.push(`Saved to ${show(saved)}.`);
    else if (copied) parts.push('Copied to the clipboard.');
    else return { summary: 'Screenshot failed', body: 'Nothing was kept. Check the session log for details.' };
    return { summary: 'Screenshot captured', body: parts.join(' ') };
}
