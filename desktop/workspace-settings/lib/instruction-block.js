// Adds one marked block to a tool's own instructions file, and takes it out
// again. Only the text between the two markers belongs to Workspace. A file
// that is a link, or in a linked folder, is managed somewhere else. It is left
// alone unless the caller names the real file.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { realPath } from '../../workspace-assistant/registry.js';

const MAX_FILE = 1024 * 1024;
const eolOf = (doc) => (/(\r?)\n/.exec(doc)?.[1] ? '\r\n' : '\n');

const isFile = (path) => GLib.file_test(path, GLib.FileTest.IS_REGULAR);
const OWN_UID = new Gio.Credentials().get_unix_user();

// These variables move a tool's whole folder.
const MOVED = { '.claude/': 'CLAUDE_CONFIG_DIR', '.codex/': 'CODEX_HOME' };
const size = (path) => {
    try { return Gio.File.new_for_path(path).query_info('standard::size', 0, null).get_size(); } catch { return 0; }
};

/** The file `tool` reads for every project (see `instructions` in registry.js). */
export function instructionsPath(tool, home = GLib.get_home_dir(), env = (name) => GLib.getenv(name)) {
    const at = tool.instructions;
    if (!at) return null;
    const full = (f) => {
        const [base, name] = Object.entries(MOVED).find(([dir]) => f.startsWith(dir)) ?? [];
        const moved = name && env(name);
        return moved?.startsWith('/') ? `${moved.replace(/\/+$/, '')}/${f.slice(base.length)}` : `${home}/${f}`;
    };
    const there = (list) => (list ?? []).map(full).find((f) => isFile(f) || GLib.file_test(f, GLib.FileTest.IS_SYMLINK));
    const own = full(at.file);
    // A tool skips an empty file that would replace the usual one.
    const over = there((at.over ?? []).filter((f) => !isFile(full(f)) || size(full(f))));
    return over ?? (GLib.file_test(own, GLib.FileTest.EXISTS) || GLib.file_test(own, GLib.FileTest.IS_SYMLINK) ? own : there(at.under) ?? own);
}

function stat(path) {
    return Gio.File.new_for_path(path).query_info(
        'standard::type,standard::size,unix::inode,unix::nlink,unix::mode,unix::uid,unix::gid,time::modified,time::modified-usec,time::changed,time::changed-usec,access::can-read,access::can-write',
        Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
}
const readableSize = (info) => info.get_file_type() === Gio.FileType.REGULAR && info.get_size() <= MAX_FILE;
const identity = (info) => [info.get_attribute_uint64('unix::inode'), info.get_attribute_uint64('time::modified'),
    info.get_attribute_uint32('time::modified-usec'), info.get_attribute_uint64('time::changed'),
    info.get_attribute_uint32('time::changed-usec'), info.get_size()].join(':');

function read(path) {
    try {
        const bytes = GLib.file_get_contents(path)[1];
        if (bytes.length > MAX_FILE || bytes.includes(0)) return null;
        return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
    } catch {
        return null;
    }
}

const backupDir = () => `${GLib.get_user_state_dir()}/workspace/ai-instructions`;

/** Access lists, the security label and notes of other programs, by name. */
function extras(file) {
    const info = file.query_info('xattr::*,xattr-sys::*', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
    return new Map(['xattr', 'xattr-sys'].flatMap((space) => info.list_attributes(space) ?? [])
        .map((name) => [name, info.get_attribute_as_string(name)]));
}

/** The new text next to the old file, already with its mode, group and extras. */
function staged(path, text, { mode, gid }) {
    const file = Gio.File.new_for_path(`${GLib.path_get_dirname(path)}/.${GLib.path_get_basename(path)}.workspace-${GLib.random_int().toString(16)}`);
    try {
        GLib.file_set_contents_full(file.get_path(), text,
            GLib.FileSetContentsFlags.CONSISTENT | GLib.FileSetContentsFlags.DURABLE, mode === undefined ? 0o644 : 0o600);
        if (mode === undefined) return file;
        const own = file.query_info('unix::gid', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null).get_attribute_uint32('unix::gid');
        if (gid !== undefined && gid !== own) file.set_attribute_uint32('unix::gid', gid, Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        // After the group: changing the group clears some mode bits.
        file.set_attribute_uint32('unix::mode', mode, Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        const wanted = extras(Gio.File.new_for_path(path));
        const got = extras(file);
        for (const [name, value] of wanted)
            if (got.get(name) !== value) file.set_attribute_string(name, value, Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        // The folder can give new files an access list that the old one never had.
        if (extras(file).size !== wanted.size) throw new Error('the new file would have other access rights');
        return file;
    } catch (e) {
        GLib.unlink(file.get_path());
        throw e;
    }
}

/**
 * One kind of block, named by its two marker lines.
 *
 * Taking a block out gives the old text back byte for byte. To know how the
 * text ended before, the block ends like the text did: with a line break, or
 * without one.
 */
export function instructionBlock(begin, end) {
    const blockFor = (text, eol = '\n') => [begin, ...text.trim().split('\n'), end].join(eol);

    // Where the one block is: { from, to, eol }, null when there is none, or 'damaged'.
    function findBlock(doc) {
        const from = doc.indexOf(begin);
        const last = doc.indexOf(end);
        if (from < 0 && last < 0) return null;
        if (from < 0 || last < from || doc.indexOf(begin, from + 1) >= 0 || doc.indexOf(end, last + 1) >= 0) return 'damaged';
        return { from, to: last + end.length, eol: doc.startsWith('\r\n', from + begin.length) ? '\r\n' : '\n' };
    }

    /**
     * `doc` with the block added at the end, or brought up to date where it
     * is. Null for a file that does not exist yet. Returns null when the
     * markers are damaged or the text holds one.
     */
    function withBlock(doc, text) {
        if (text.includes(begin) || text.includes(end)) return null;
        if (doc === null) return `${blockFor(text)}\n`;
        const at = findBlock(doc);
        if (at === 'damaged') return null;
        if (at) return doc.slice(0, at.from) + blockFor(text, at.eol) + doc.slice(at.to);
        const eol = eolOf(doc);
        if (!doc) return blockFor(text);
        return doc.endsWith('\n') ? doc + eol + blockFor(text, eol) + eol : doc + eol + eol + blockFor(text, eol);
    }

    /** The block in `doc` with its markers, or ''. */
    function blockIn(doc) {
        const at = findBlock(doc);
        return at && at !== 'damaged' ? doc.slice(at.from, at.to) : '';
    }

    /** `doc` without the block and the empty line above it. Null when its markers are damaged. */
    function withoutBlock(doc) {
        const at = findBlock(doc);
        if (at === 'damaged') return null;
        if (!at) return doc;
        const { eol } = at;
        const cut = (text) => (text.endsWith(eol) ? text.slice(0, -eol.length) : text);
        let before = doc.slice(0, at.from);
        let after = doc.slice(at.to);
        if (!after) return cut(cut(before));
        if (after.startsWith(eol)) after = after.slice(eol.length);
        if (cut(before) !== before && cut(before).endsWith('\n')) before = cut(before);
        return before + after;
    }

    /**
     * What is at `path` now:
     *   { state, target, text, id, mode }
     * state is missing, absent (no block), current, old (another version of the
     * block), damaged, linked (target is the real file, `inside` says the text is
     * there already), unreadable, readonly, foreign (another user owns it) or
     * unusable (not a text file, too big).
     */
    function inspect(path, text, home = GLib.get_home_dir()) {
        // Compare below the home folder: the home folder itself may be a link.
        const dir = realPath(home) ?? home;
        const inHome = path.startsWith(`${home}/`) ? dir + path.slice(home.length) : path;
        for (let at = inHome; at !== dir && at.length > 1; at = GLib.path_get_dirname(at)) {
            if (!GLib.file_test(at, GLib.FileTest.IS_SYMLINK)) continue;
            const target = realPath(inHome);
            let doc = null;
            try {
                if (target && readableSize(stat(target))) doc = read(target);
            } catch { /* The target is unavailable. */ }
            return { state: 'linked', target, inside: !!doc && (doc.includes(begin) || doc.includes(text.trim())) };
        }
        let info;
        try {
            info = stat(path);
        } catch (e) {
            if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)) return { state: 'missing', text: '', id: null };
            return { state: 'unreadable' };
        }
        if (!readableSize(info)) return { state: 'unusable' };
        if (info.get_attribute_uint32('unix::uid') !== OWN_UID) return { state: 'foreign' };
        // A second name for the same file would keep the old text.
        if (info.get_attribute_uint32('unix::nlink') > 1) return { state: 'linked', target: null, hardLink: true, inside: false };
        if (!info.get_attribute_boolean('access::can-read')) return { state: 'unreadable' };
        const doc = read(path);
        if (doc === null) return { state: 'unusable' };
        const at = findBlock(doc);
        const state = at === 'damaged' ? 'damaged' : !info.get_attribute_boolean('access::can-write') ? 'readonly'
            : !at ? 'absent' : doc.slice(at.from, at.to) === blockFor(text, at.eol) ? 'current' : 'old';
        return { state, text: doc, id: identity(info), mode: info.get_attribute_uint32('unix::mode') & 0o7777,
                gid: info.get_attribute_uint32('unix::gid'), has: !!at && at !== 'damaged' };
    }

    /**
     * Add (or bring up to date) the block at `path`, or remove it when `text` is
     * null. `seen` is what inspect() returned when the user looked at it: the file
     * is left alone when it changed since. Returns { ok, backup } or { ok: false,
     * why } with why one of changed, failed or the state that forbids writing.
     */
    function writeBlock(path, text, seen, { home = GLib.get_home_dir(), beforeWrite = null } = {}) {
        const now = inspect(path, text ?? '', home);
        if (!['missing', 'absent', 'current', 'old'].includes(now.state)) return { ok: false, why: now.state };
        if (now.id !== seen.id || now.text !== seen.text) return { ok: false, why: 'changed' };
        const next = text === null ? withoutBlock(now.text) : withBlock(now.state === 'missing' ? null : now.text, text);
        if (next === null) return { ok: false, why: 'damaged' };
        if (next === now.text) return { ok: true, backup: null };
        if (new TextEncoder().encode(next).length > MAX_FILE) return { ok: false, why: 'unusable' };
        let backup = null;
        let stage = null;
        try {
            if (now.state !== 'missing') {
                GLib.mkdir_with_parents(backupDir(), 0o700);
                const name = (path.startsWith(`${home}/`) ? path.slice(home.length + 1) : path.slice(1)).replaceAll('/', '-').replace(/^\./, '').slice(-120);
                backup = `${backupDir()}/${GLib.DateTime.new_now_local().format('%Y%m%d-%H%M%S')}-${GLib.random_int().toString(16)}-${name}`;
                GLib.file_set_contents_full(backup, now.text, GLib.FileSetContentsFlags.CONSISTENT, 0o600);
            } else {
                GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
            }
            // Workspace made this file when the block ends with a line break and nothing is above it.
            const remove = !next && now.text.endsWith('\n');
            if (!remove) stage = staged(path, next, now);
            beforeWrite?.();
            // Look again right before replacing it: an agent may be editing its own file.
            const last = inspect(path, text ?? '', home);
            if (last.id !== now.id || last.state !== now.state) return { ok: false, why: 'changed' };
            if (remove) {
                if (GLib.unlink(path) !== 0) return { ok: false, why: 'failed' };
            } else {
                // A new file never replaces one that appeared since.
                stage.move(Gio.File.new_for_path(path), Gio.FileCopyFlags.NOFOLLOW_SYMLINKS | Gio.FileCopyFlags.NO_FALLBACK_FOR_MOVE
                    | (now.state === 'missing' ? 0 : Gio.FileCopyFlags.OVERWRITE), null, null);
                stage = null;
            }
            return { ok: true, backup };
        } catch (e) {
            logError(e, `workspace-settings: could not change ${path}`);
            return { ok: false, why: 'failed' };
        } finally {
            if (stage) GLib.unlink(stage.get_path());
        }
    }

    return { blockFor, blockIn, withBlock, withoutBlock, inspect, writeBlock };
}

export const BEGIN = '<!-- Workspace AI workspaces: begin. Workspace Settings manages this part. -->';
export const END = '<!-- Workspace AI workspaces: end -->';
export const { blockFor, withBlock, withoutBlock, inspect, writeBlock } = instructionBlock(BEGIN, END);
