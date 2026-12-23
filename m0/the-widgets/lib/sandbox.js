// Starts a program with no home, no network, no buses and no display, that can
// start no other process. Widget code and picture files only ever run in here. If
// the sandbox cannot start, nothing runs.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { oneLine } from './text.js';
import { RUN_MEMORY, STACK } from './budget.js';

const KIT = GLib.build_filenamev([GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]), '..', 'sandbox']);
const CPU_SECONDS = 5;

// What a widget may hand in: its JavaScript files, as text. Nothing else of its
// folder is inside, so no file of it can be loaded as a program.
const CODE_FILES = 64;
const CODE_BYTES = 2 * 1024 * 1024;
const CODE_DEPTH = 4;
const CODE_ENTRIES = 500;

Gio._promisify(Gio.File.prototype, 'enumerate_children_async');
Gio._promisify(Gio.FileEnumerator.prototype, 'next_files_async');
Gio._promisify(Gio.FileEnumerator.prototype, 'close_async');
Gio._promisify(Gio.File.prototype, 'read_async');
Gio._promisify(Gio.InputStream.prototype, 'read_bytes_async');
Gio._promisify(Gio.InputStream.prototype, 'close_async');

// System calls a widget has no use for, by machine: [AUDIT_ARCH, clone, mmap, prctl, calls].
// No fork, no sockets, no new namespaces, no kernel features with a poor record.
const CALLS = {
    x86_64: [0xc000003e, 56, 9, 157, [57, 58, 435, 272, 308, 165, 166, 155, 101, 310, 311, 250, 248, 249, 321, 298, 323, 425, 426, 427,
        246, 175, 313, 176, 303, 304, 319, 447, 29, 64, 68, 41, 53, 240, 135, 179, 428, 429, 430, 431, 432, 442, 103, 163, 167, 169]],
    aarch64: [0xc00000b7, 220, 222, 167, [435, 97, 268, 40, 39, 41, 117, 270, 271, 219, 217, 218, 280, 241, 282, 425, 426, 427,
        104, 105, 273, 106, 264, 265, 279, 447, 194, 190, 186, 198, 199, 180, 92, 60, 428, 429, 430, 431, 432, 442, 116, 89, 224, 142]],
};

/** The seccomp filter for `machine`, or null for one this list does not know. */
function filterFor(machine) {
    if (!CALLS[machine]) return null;
    const [arch, clone, mmap, prctl, calls] = CALLS[machine];
    const [LOAD, EQ, GE, SET, AND, RET] = [0x20, 0x15, 0x35, 0x45, 0x54, 0x06];
    const [ALLOW, KILL] = [0x7fff0000, 0x80000000];
    const refuse = (errno) => 0x00050000 | errno;
    const ops = [
        [LOAD, 0, 0, 4], [EQ, 1, 0, arch], [RET, 0, 0, KILL],
        [LOAD, 0, 0, 0], [GE, 0, 1, 0x40000000], [RET, 0, 0, refuse(38)],
        // clone3 hides its flags behind a pointer. "Not there" makes libc use clone.
        [EQ, 0, 1, 435], [RET, 0, 0, refuse(38)],
        // clone only for a thread.
        [EQ, 0, 4, clone], [LOAD, 0, 0, 16], [SET, 0, 1, 0x10000], [RET, 0, 0, ALLOW], [RET, 0, 0, refuse(1)],
        // Shared memory without a file and memory that grows down like a stack are not
        // counted by the memory limit, so there is none of either.
        [EQ, 0, 6, mmap], [LOAD, 0, 0, 40], [SET, 2, 0, 0x100], [AND, 0, 0, 0x21], [EQ, 0, 1, 0x21], [RET, 0, 0, refuse(1)], [RET, 0, 0, ALLOW],
        // A process that turns off its end with the sandbox could outlive it.
        [EQ, 0, 4, prctl], [LOAD, 0, 0, 16], [EQ, 0, 1, 1], [RET, 0, 0, refuse(1)], [RET, 0, 0, ALLOW],
        ...calls.flatMap((nr) => [[EQ, 0, 1, nr], [RET, 0, 0, refuse(1)]]),
        [RET, 0, 0, ALLOW],
    ];
    const view = new DataView(new ArrayBuffer(ops.length * 8));
    ops.forEach(([code, yes, no, k], i) => {
        view.setUint16(i * 8, code, true);
        view.setUint8(i * 8 + 2, yes);
        view.setUint8(i * 8 + 3, no);
        view.setUint32(i * 8 + 4, k, true);
    });
    return new Uint8Array(view.buffer);
}

// The machine this gjs was built for, from the header of its own program file. A
// computer may hold the libraries of others too.
let machine = null;
function thisMachine() {
    if (machine) return machine;
    const file = Gio.File.new_for_path('/proc/self/exe').read(null);
    const head = file.read_bytes(20, null).toArray();
    file.close(null);
    machine = { 62: 'x86_64', 183: 'aarch64' }[head[18] | (head[19] << 8)] ?? 'other';
    return machine;
}

let cachedBins = null;
let cachedPath = null;
let cachedUsr = null;
let cachedFilter = null;

function resolveBins() {
    const pathEnv = GLib.getenv('PATH') ?? '';
    if (cachedBins && cachedPath === pathEnv) return cachedBins;
    const found = {};
    for (const [program, pkg] of [['bwrap', 'bubblewrap'], ['prlimit', 'util-linux'], ['choom', 'util-linux'], ['gjs', 'gjs']]) {
        const path = GLib.find_program_in_path(program);
        if (!path) return { error: `Widgets need "${program}". Install the package ${pkg}.` };
        found[program] = path;
    }
    if (thisMachine() === 'other') return { error: 'Widgets do not run on this kind of processor yet.' };
    cachedBins = found;
    cachedPath = pathEnv;
    return found;
}

function resolveUsr() {
    if (cachedUsr) return cachedUsr;
    cachedUsr = ['lib', 'lib64', 'lib32', 'bin', 'sbin'].flatMap((d) => {
        const path = `/${d}`;
        if (!GLib.file_test(path, GLib.FileTest.EXISTS)) return [];
        return GLib.file_test(path, GLib.FileTest.IS_SYMLINK) ? ['--symlink', GLib.file_read_link(path), path] : ['--ro-bind', path, path];
    });
    return cachedUsr;
}

const utf8 = new TextDecoder('utf-8', { fatal: true });

/**
 * The JavaScript files of the widget folder `dir` as [[path inside the folder, bytes]].
 * Only text: a file with a zero byte or broken UTF-8 cannot be JavaScript, and every
 * program file has zero bytes. A folder holds only files and folders, at most
 * CODE_ENTRIES of them and CODE_DEPTH deep. GIO reads it on its own threads, so a
 * large folder never stops the desktop. Rejects with a plain sentence.
 */
// A file name can hold any character but "/", so it is cleaned before it goes
// into an error that the host stores and prints.
const shown = (path) => oneLine(path, 200);
const TOO_LARGE = 'The JavaScript files of a widget can have at most 2 MB together';

// A file's bytes, or the TOO_LARGE error once more than `max` bytes come.
async function readAtMost(file, max) {
    const stream = await file.read_async(GLib.PRIORITY_DEFAULT, null);
    try {
        const parts = [];
        let got = 0;
        for (;;) {
            const part = (await stream.read_bytes_async(Math.min(1048576, max + 1 - got), GLib.PRIORITY_DEFAULT, null)).toArray();
            if (part.length === 0) break;
            got += part.length;
            if (got > max) throw new Error(TOO_LARGE);
            parts.push(part);
        }
        const out = new Uint8Array(got);
        parts.reduce((at, part) => { out.set(part, at); return at + part.length; }, 0);
        return out;
    } finally {
        stream.close_async(GLib.PRIORITY_DEFAULT, null).catch(() => {});
    }
}

export async function widgetCode(dir) {
    const files = [];
    let total = 0;
    let entries = 0;
    const walk = async (at, depth) => {
        const list = await Gio.File.new_for_path(GLib.build_filenamev([dir, at])).enumerate_children_async(
            'standard::name,standard::type,standard::size', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, GLib.PRIORITY_DEFAULT, null);
        try {
            for (let batch = await list.next_files_async(50, GLib.PRIORITY_DEFAULT, null); batch.length > 0; batch = await list.next_files_async(50, GLib.PRIORITY_DEFAULT, null)) {
                for (const i of batch) {
                    const name = i.get_name();
                    const path = at ? `${at}/${name}` : name;
                    if (name.startsWith('.')) continue;
                    if (++entries > CODE_ENTRIES) throw new Error(`A widget folder can hold at most ${CODE_ENTRIES} files and folders`);
                    const type = i.get_file_type();
                    if (type === Gio.FileType.DIRECTORY) {
                        if (depth >= CODE_DEPTH) throw new Error(`${shown(path)} is more than ${CODE_DEPTH} folders deep`);
                        await walk(path, depth + 1);
                        continue;
                    }
                    if (type !== Gio.FileType.REGULAR) throw new Error(`${shown(path)} is a link or a special file. A widget folder holds only files and folders`);
                    if (!/^[\w.-]+\.js$/.test(name)) continue;
                    if (files.length >= CODE_FILES) throw new Error(`A widget can have at most ${CODE_FILES} JavaScript files`);
                    // Measured first and read with a limit, so a huge file never enters memory.
                    if (total + i.get_size() > CODE_BYTES) throw new Error(TOO_LARGE);
                    const bytes = await readAtMost(Gio.File.new_for_path(GLib.build_filenamev([dir, path])), CODE_BYTES - total);
                    total += bytes.length;
                    if (bytes.includes(0)) throw new Error(`${shown(path)} is not JavaScript text`);
                    try { utf8.decode(bytes); } catch (e) { throw new Error(`${shown(path)} is not JavaScript text in UTF-8`); }
                    files.push([path, bytes]);
                }
            }
        } finally {
            list.close_async(GLib.PRIORITY_DEFAULT, null).catch(() => {});
        }
    };
    await walk('', 0);
    if (!files.some(([p]) => p === 'widget.js')) throw new Error('The widget folder has no widget.js');
    return files;
}

/**
 * The start of a command line that makes its process the first the kernel ends
 * when the widgets run out of memory, never the host. Every process the host
 * starts gets it, and what they start inherits it.
 */
export const firstToGo = () => [cachedBins?.choom ?? GLib.find_program_in_path('choom'), '-n', '1000', '--'];

/**
 * Start sandbox/`script`. Returns the Gio.Subprocess with pipes for stdin, stdout
 * and stderr. `data` are files made from bytes, as [path inside, bytes], and
 * `binds` single files shown read only, as [path outside, path inside].
 * `memory` is the data it may hold, from lib/budget.js.
 */
export function startInSandbox(script, { data = [], binds = [], memory = RUN_MEMORY } = {}) {
    const bins = resolveBins();
    if (bins.error) throw new Error(bins.error);
    const zone = GLib.TimeZone.new_local().get_identifier();
    const usr = resolveUsr();
    const argv = [bins.choom, '-n', '1000', '--', bins.bwrap, '--unshare-all', '--unshare-user', '--die-with-parent', '--new-session', '--clearenv',
        '--setenv', 'PATH', '/usr/bin:/bin', '--setenv', 'HOME', '/nowhere', '--setenv', 'LANG', GLib.getenv('LC_ALL') || GLib.getenv('LANG') || 'C.UTF-8',
        '--setenv', 'TZ', zone.startsWith('/') ? 'UTC' : zone, '--setenv', 'GIO_USE_VFS', 'local', '--setenv', 'GSETTINGS_BACKEND', 'memory',
        '--ro-bind', '/usr', '/usr', ...usr, '--ro-bind-try', '/etc/ld.so.cache', '/etc/ld.so.cache',
        '--ro-bind', KIT, '/kit',
        ...[...new Set(data.flatMap(([to]) => to.split('/').slice(1, -1).map((_d, i, all) => `/${all.slice(0, i + 1).join('/')}`)))].flatMap((d) => ['--dir', d]),
        ...data.flatMap(([to], i) => ['--ro-bind-data', String(4 + i), to]),
        ...binds.flatMap(([from, to]) => ['--ro-bind', from, to]),
        '--remount-ro', '/', '--chdir', '/', '--seccomp', '3', '--',
        bins.prlimit, `--data=${memory}`, `--stack=${STACK}`, `--cpu=${CPU_SECONDS}:${CPU_SECONDS + 1}`, '--nofile=64', '--core=0', '--fsize=0', '--',
        bins.gjs, '-m', `/kit/${script}`];
    const launcher = new Gio.SubprocessLauncher({
        flags: Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE,
    });
    launcher.unsetenv('LD_PRELOAD');
    try {
        cachedFilter ??= filterFor(thisMachine());
        launcher.take_fd(dataFd(cachedFilter), 3);
        data.forEach(([, bytes], i) => launcher.take_fd(dataFd(bytes), 4 + i));
        return launcher.spawnv(argv);
    } finally {
        // Its copies of the files stay open until then.
        launcher.close();
    }
}

// The filter and the files reach bwrap as open files with no name left on the disk.
function dataFd(bytes) {
    const [tmpFd, path] = GLib.file_open_tmp('widget-XXXXXX');
    GLib.close(tmpFd);
    try {
        // The file is unlinked immediately after opening, so it needs no fsync or atomic rename.
        GLib.file_set_contents_full(path, bytes, GLib.FileSetContentsFlags.NONE, 0o600);
        // The launcher sets up the child's stdin, stdout and stderr before it moves
        // these files, so a number below 3 would be lost. Hold those and open again.
        const low = [];
        let fd = GLib.open(path, 0o2000000, 0); // O_RDONLY | O_CLOEXEC
        while (fd >= 0 && fd < 3) {
            low.push(fd);
            fd = GLib.open(path, 0o2000000, 0);
        }
        low.forEach((n) => GLib.close(n));
        if (fd < 0) throw new Error('Workspace could not open a file for the sandbox');
        return fd;
    } finally {
        GLib.unlink(path);
    }
}
