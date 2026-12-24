// Virus scans: which folders, how the scanner is called, and what its answer means.
// Shared by the Settings page and tools/virus-scan.js, which runs the scans.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { fileSystemOf } from './snapper.js';

const path = (...parts) => GLib.build_filenamev(parts);
export const HOME = GLib.get_home_dir();
const CONFIG_PATH = path(GLib.get_user_config_dir(), 'workspace', 'virus-scan.json');
export const STATE_DIR = path(GLib.get_user_state_dir(), 'workspace', 'virus-scan');
export const RESULT_PATH = path(STATE_DIR, 'last-scan.json');
// Progress changes every second while a scan runs, so it stays in memory (tmpfs).
export const PROGRESS_PATH = path(GLib.get_user_runtime_dir(), 'workspace-virus-scan.json');
export const QUARANTINE_DIR = path(GLib.get_user_data_dir(), 'workspace', 'quarantine');
// A running scan owns this name on the session bus: one scan at a time, and the page
// knows at once when a scan ends, also when it crashed.
export const BUS_NAME = 'org.workspacedesktop.VirusScan';

export const DEFAULTS = { folders: [HOME], exclude: [path(HOME, '.cache')] };
/** More finds than this are counted but not listed. */
export const MAX_FINDS = 500;

// A line break in a folder name would split lines in the config files and outputs
// these paths end up in.
const usable = (p) => typeof p === 'string' && GLib.path_is_absolute(p) && !/[\u0000-\u001f\u007f]/.test(p);
export const cleanFolders = (list) => [...new Set((Array.isArray(list) ? list : []).filter(usable)
    .map((p) => GLib.canonicalize_filename(p, null)))].slice(0, 50);

const readJson = (file) => {
    try {
        const doc = JSON.parse(new TextDecoder().decode(GLib.file_get_contents(file)[1]));
        return doc && typeof doc === 'object' && !Array.isArray(doc) ? doc : null;
    } catch (e) {
        return null;
    }
};

export const writeJson = (file, doc) => {
    GLib.mkdir_with_parents(GLib.path_get_dirname(file), 0o700);
    GLib.file_set_contents_full(file, `${JSON.stringify(doc, null, 2)}\n`,
        GLib.FileSetContentsFlags.CONSISTENT, 0o600);
};

/** The folders to scan and to leave out. A missing or broken file means the defaults. */
export function loadChoice() {
    const doc = readJson(CONFIG_PATH);
    const folders = cleanFolders(doc?.folders);
    return {
        folders: folders.length ? folders : [...DEFAULTS.folders],
        exclude: doc && Array.isArray(doc.exclude) ? cleanFolders(doc.exclude) : [...DEFAULTS.exclude],
    };
}

export const saveChoice = (choice) => writeJson(CONFIG_PATH,
    { folders: cleanFolders(choice.folders), exclude: cleanFolders(choice.exclude) });

const count = (n) => (Number.isSafeInteger(n) && n >= 0 ? n : 0);

/** A progress or result file as a complete object, or null. */
export function readScan(file) {
    const d = readJson(file);
    if (!d) return null;
    const finds = (Array.isArray(d.finds) ? d.finds : [])
        .filter((f) => typeof f?.path === 'string' && typeof f?.virus === 'string').slice(0, MAX_FINDS);
    return {
        state: ['counting', 'scanning', 'done', 'cancelled', 'failed'].includes(d.state) ? d.state : 'failed',
        scheduled: d.scheduled === true,
        engine: d.engine === 'service' ? 'service' : 'program',
        started: count(d.started),
        finished: count(d.finished),
        total: count(d.total),
        scanned: count(d.scanned),
        unreadable: count(d.unreadable),
        oddNames: count(d.oddNames),
        issues: (Array.isArray(d.issues) ? d.issues : []).filter((i) => i?.reason === 'walk'
            || i?.reason === 'scanner' || i?.reason === 'unanswered' || (i?.reason === 'missing' && usable(i.path))),
        found: Number.isSafeInteger(d.found) ? count(d.found) : finds.length,
        finds,
        error: typeof d.error === 'string' ? d.error.slice(0, 300) : '',
    };
}

// --- how the tools are called ------------------------------------------------------

export const under = (path, folders) => folders.some((f) => f === '/' || path === f || path.startsWith(`${f}/`));

// A replacement character can stand for several different names. Never move a guess.
export const uncertainName = (path) => path.includes('\ufffd');

const DISKS = '/dev/disk/by-uuid';
/** The number a file system got when it was made. A disk keeps it in every port. */
function diskNumber(source) {
    let device = source;
    try { device = GLib.file_read_link(source); } catch (e) { /* not a link */ }
    device = GLib.path_get_basename(device);
    try {
        const dir = GLib.Dir.open(DISKS, 0);
        for (let name = dir.read_name(); name !== null; name = dir.read_name())
            if (GLib.path_get_basename(GLib.file_read_link(`${DISKS}/${name}`)) === device) return name;
    } catch (e) { /* a system without these links */ }
    return source;
}

/** Which disk holds `path` and where it is mounted, also when the last folders are gone. */
export function mountOf(path) {
    do path = GLib.path_get_dirname(path); while (!GLib.file_test(path, GLib.FileTest.IS_DIR));
    const fs = fileSystemOf(path, new TextDecoder().decode(GLib.file_get_contents('/proc/self/mountinfo')[1]));
    return `${fs.point} ${fs.root} ${diskNumber(`${fs.source}`)}`;
}

/** The real folder of a file, behind any links. */
export function folderOf(path) {
    const fd = GLib.open(`${GLib.path_get_dirname(path)}/.`, 0, 0);
    if (fd < 0) return '';
    try { return GLib.file_read_link(`/proc/self/fd/${fd}`); } finally { GLib.close(fd); }
}

/** Another disk, or none, is where the one with this report was. */
export const diskAway = ({ path, mount }) => !!mount && mountOf(path) !== mount;

/** A missing file is gone, unless its disk is not here to tell. */
export function stillReported(find) {
    if (uncertainName(find.path)) return true;
    try {
        Gio.File.new_for_path(find.path).query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        return true;
    } catch (e) {
        return e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.PERMISSION_DENIED)
            || diskAway(find);
    }
}

const globEscape = (p) => p.replace(/[\\*?[\]]/g, '\\$&');
const regexEscape = (p) => p.replace(/[\\^$.*+?()[\]{}|]/g, '\\$&');

/**
 * find for the files to scan. File names with a line break in them are left to a
 * second call (`odd`): the scanner answers line by line, and such a name could forge
 * a result for another file.
 */
export function findArgs({ folders, exclude }, { odd = false } = {}) {
    const prune = exclude.flatMap((p, i) => [...(i ? ['-o'] : []), '-path', globEscape(p)]);
    return ['find', '-H', ...folders, '-ignore_readdir_race', ...(prune.length ? ['(', ...prune, ')', '-prune', '-o'] : []),
        '-type', 'f', ...(odd ? [] : ['!']), '-path', '*\n*'];
}

/** One find walk that prints 'o' for names with a line break and '.' for every other file. */
export function countFindArgs({ folders, exclude }) {
    const prune = exclude.flatMap((p, i) => [...(i ? ['-o'] : []), '-path', globEscape(p)]);
    return ['find', '-H', ...folders, '-ignore_readdir_race', ...(prune.length ? ['(', ...prune, ')', '-prune', '-o'] : []),
        '-type', 'f', '(', '-path', '*\n*', '-printf', 'o', '-o', '-printf', '.', ')'];
}

/** Through the scanner service: many small calls that cost nothing to start. */
export const serviceArgs = () => ['xargs', '-0', '-r', '-n', '256',
    'clamdscan', '--fdpass', '--no-summary', '--stdout', '--'];

/** Without the service: one call, because each start loads all the definitions. */
export const programArgs = ({ folders, exclude }) => ['clamscan', '--recursive', '--max-dir-recursion=2048', '--no-summary', '--stdout',
    '--exclude=\n', '--exclude-dir=\n',
    ...exclude.flatMap((p) => [`--exclude-dir=^${regexEscape(p)}(/|$)`, `--exclude=^${regexEscape(p)}$`]),
    '--', ...folders];

/** One line of scanner output: { kind: 'clean' | 'found' | 'unreadable' | 'fatal' }, or null. */
export function parseLine(line) {
    if (line.startsWith("ERROR: Can't access file ")) return { kind: 'unreadable' };
    if (/^(ERROR|LibClamAV Error): /.test(line)) return { kind: 'fatal', text: line.slice(0, 300) };
    if (!line.startsWith('/')) return null;
    const found = /^(.+): (\S+) FOUND$/.exec(line);
    if (found) return { kind: 'found', path: found[1], virus: found[2] };
    const clean = /: (OK|Empty file)$/.exec(line);
    if (clean) return { kind: 'clean', path: line.slice(0, clean.index) };
    if (/: (Excluded|Symbolic link)$/.test(line)) return null;
    if (/: .*(ERROR|[Ff]ailed to open|[Aa]ccess denied|[Pp]ermission denied|No such file|Can't access)/.test(line))
        return { kind: 'unreadable' };
    return null;
}

const PIECE = 4096;
const READS_BEFORE_CLEANUP = 2000;

/** Pass everything from `stream` to `onBytes`. A scan gets millions of short
 * replies. GJS does not see the memory behind them, so without the cleanup
 * here a scan of a home folder grew to several GB. */
export async function readAll(stream, onBytes) {
    for (let reads = 1; ; reads += 1) {
        const bytes = await new Promise((resolve, reject) => stream.read_bytes_async(
            PIECE, GLib.PRIORITY_DEFAULT, null, (s, res) => {
                try { resolve(s.read_bytes_finish(res)); } catch (e) { reject(e); }
            }));
        if (bytes.get_size() === 0) return;
        onBytes(bytes);
        if (reads % READS_BEFORE_CLEANUP === 0) System.gc();
    }
}

/** Splits output that arrives in pieces into lines, on bytes, so a character that
 * arrives in two halves stays whole. Bytes that are not UTF-8 become U+FFFD. */
export function lineReader(onLine) {
    const decoder = new TextDecoder();
    let rest = [];
    const decode = (last) => {
        const all = new Uint8Array(rest.reduce((n, p) => n + p.length, 0) + last.length);
        let at = 0;
        for (const p of [...rest, last]) {
            all.set(p, at);
            at += p.length;
        }
        rest = [];
        return decoder.decode(all);
    };
    return {
        push(bytes) {
            const end = bytes.lastIndexOf(10);
            if (end >= 0) decode(bytes.subarray(0, end)).split('\n').forEach(onLine);
            if (end + 1 < bytes.length) rest.push(bytes.slice(end + 1));
        },
        end() {
            const line = decode(new Uint8Array());
            if (line) onLine(line);
        },
    };
}

// --- files on disk -----------------------------------------------------------------

/** Call `changed` when a file is written, replaced or removed. Returns the stop function. */
export function watchFile(file, changed) {
    let monitor = null;
    try {
        monitor = Gio.File.new_for_path(file).monitor(Gio.FileMonitorFlags.WATCH_MOVES, null);
        monitor.connect('changed', () => changed());
    } catch (e) { /* no file notifications here: the page still reads the file on map */ }
    return () => monitor?.cancel();
}
