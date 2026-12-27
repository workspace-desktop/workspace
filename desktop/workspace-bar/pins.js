// The pinned dock's pin list, pins.json in the dock's state directory. Everything
// that pins goes through here: the dock itself, drops on the dock and the taskbar,
// the taskbar's "Pin <app>", and the desktop icons' "Pin to dock". No Gtk, so the
// wallpaper process can use it too.
//
// A pin is { kind: 'app', app: '<app id>', exec?: '/abs/path' } or
// { kind: 'file', path: '/abs/path' }. The file is user-writable and any process
// running as the user can rewrite it, so reading validates every entry: absolute
// paths only (a relative one would be searched in PATH when run), no NUL or
// control characters in an app id, bounded lengths and count, and only a regular
// file of bounded size is read at all (a FIFO there would block the reader).

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { ELF_READ_BYTES, elfHeader, hostElfHeader, isAppImageName, isElf, readStartAsync, runFileOnCore } from '../workspace-launcher/apps.js';

export { isElf, runFileOnCore };
export { refuseLaunch } from '../workspace-launcher/apps.js';
import { resolveConfigPath } from '../workspace-theme/config-path.js';

const DOCK_UUID = 'pinned-dock@workspace';
export const MAX_PINS = 200;
// Files taken from one drop. A drag of a whole folder's contents pins the first
// ones and drops the rest instead of filling the dock with thousands of icons.
export const MAX_DROP = 32;
const MAX_PATH = 4096;
const MAX_APP_ID = 255;
// Room for MAX_PINS pins with MAX_PATH paths. writePins refuses a list larger
// than this rather than write a file readPins would then reject.
const MAX_FILE_BYTES = 1024 * 1024;

// Where the dock keeps its pins (the bar's dataDir for the dock).
export function pinsPath(stateDir = GLib.get_user_state_dir()) {
    return GLib.build_filenamev([stateDir, 'workspace', 'bar', DOCK_UUID, 'pins.json']);
}

const CONTROL = /[\u0000-\u001f\u007f]/;

const utf8Length = (s) => new TextEncoder().encode(s).length;

function validPath(p) {
    return typeof p === 'string' && p.startsWith('/') && !p.includes('\0')
        && p.length <= MAX_PATH && utf8Length(p) <= MAX_PATH;
}

// A desktop id: no control characters and no '/', which would make it a path
// (the dock's seed refuses those too).
function validAppId(a) {
    return typeof a === 'string' && a.length > 0 && a.length <= MAX_APP_ID
        && !CONTROL.test(a) && !a.includes('/');
}

// One pin as read from the file, or null when it is not a usable pin. Unknown
// fields stay, so a newer shell's additions survive an older one's rewrite; an
// `exec` that is not one absolute path is dropped.
function normalizePin(p) {
    if (!p || typeof p !== 'object' || Array.isArray(p)) return null;
    if (p.kind === 'app' && validAppId(p.app)) {
        const pin = { ...p };
        if ('exec' in pin && !validPath(pin.exec)) delete pin.exec;
        return pin;
    }
    if (p.kind === 'file' && validPath(p.path)) return { ...p };
    return null;
}

// What makes two pins the same pin.
export function pinIdentity(p) {
    return p.kind === 'app' ? `app:${p.app}` : `file:${p.path}`;
}

// The valid, de-duplicated pins in pins.json text. Bad JSON is no pins.
export function parsePins(text) {
    let parsed;
    try {
        parsed = JSON.parse(text);
    } catch (e) {
        return [];
    }
    if (!Array.isArray(parsed)) return [];
    const out = [];
    const seen = new Set();
    for (const raw of parsed) {
        const pin = normalizePin(raw);
        if (!pin) continue;
        const id = pinIdentity(pin);
        if (seen.has(id)) continue;
        seen.add(id);
        out.push(pin);
        if (out.length >= MAX_PINS) break;
    }
    return out;
}

// The pins in the file at `path`, or [] when it is missing, unreadable, not a
// regular file, too big, or not a pin list.
export function readPins(path) {
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'standard::type,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > MAX_FILE_BYTES) return [];
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? parsePins(new TextDecoder().decode(bytes)) : [];
    } catch (e) {
        return [];
    }
}

// Write `list` to `path`. GLib.file_set_contents writes a temp file next to it
// and renames it over pins.json, so a reader never sees half-written JSON.
// Returns whether the write landed. Throws nothing.
export function writePins(path, list) {
    try {
        const text = `${JSON.stringify(list.slice(0, MAX_PINS), null, 2)}\n`;
        if (utf8Length(text) > MAX_FILE_BYTES) return false;
        GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
        return GLib.file_set_contents(path, text);
    } catch (e) {
        return false;
    }
}

// Move a file that is there but holds no pins this version knows out of the way, so that writing
// a new list loses nothing the user may still want to look at.
function setAside(path) {
    const file = Gio.File.new_for_path(path);
    try {
        const info = file.query_info('standard::type,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        if (info.get_file_type() === Gio.FileType.REGULAR && info.get_size() <= MAX_FILE_BYTES) {
            const [, bytes] = GLib.file_get_contents(path);
            if (bytes.length === 0) return true;
            const list = JSON.parse(new TextDecoder().decode(bytes));
            if (Array.isArray(list) && list.length === 0) return true;
        }
    } catch (e) {
        if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)) return true;
    }
    try {
        // Never over an older one.
        let to = `${path}.old`;
        for (let n = 2; GLib.file_test(to, GLib.FileTest.EXISTS); n++) to = `${path}.old-${n}`;
        return file.move(Gio.File.new_for_path(to), Gio.FileCopyFlags.NOFOLLOW_SYMLINKS, null, null);
    } catch (e) {
        return false;
    }
}

// Append the valid ones of `pins` to the file at `path`, skipping pins it holds
// already. Returns how many were added (0 also when the write failed).
export function addPins(path, pins) {
    const list = readPins(path);
    const seen = new Set(list.map(pinIdentity));
    let added = 0;
    for (const raw of pins) {
        const pin = normalizePin(raw);
        if (!pin || seen.has(pinIdentity(pin)) || list.length >= MAX_PINS) continue;
        seen.add(pinIdentity(pin));
        list.push(pin);
        added += 1;
    }
    if (!added) return 0;
    if (list.length === added && !setAside(path)) return 0;
    return writePins(path, list) ? added : 0;
}

// Remove the pin with `pin`'s identity. Returns whether one was removed.
export function removePin(path, pin) {
    const list = readPins(path);
    const id = pinIdentity(pin);
    const kept = list.filter((p) => pinIdentity(p) !== id);
    if (kept.length === list.length) return false;
    return writePins(path, kept);
}

export function isPinned(path, pin) {
    const id = pinIdentity(pin);
    return readPins(path).some((p) => pinIdentity(p) === id);
}

// The pin for a dropped or picked file: an installed app's own .desktop file
// becomes an app pin (it then launches and shows running windows like one);
// anything else, folders and AppImages included, a file pin. Null for a path
// that can't be a pin.
export function pinForPath(path) {
    if (!validPath(path)) return null;
    const base = GLib.path_get_basename(path);
    if (base.endsWith('.desktop')) {
        try {
            const info = Gio.DesktopAppInfo.new(base);
            if (info && info.get_filename() === path) return { kind: 'app', app: base.slice(0, -'.desktop'.length) };
        } catch (e) { /* not an installed entry */ }
    }
    return { kind: 'file', path };
}

const APPIMAGE_TYPES = ['application/vnd.appimage', 'application/x-iso9660-appimage'];
// Content types an ELF program may have and still run on a click. A program
// named like a picture (realelf.jpg) shows a picture's icon, so it opens instead.
const ELF_TYPES = [
    'application/x-executable', 'application/x-pie-executable', 'application/x-sharedlib',
    'application/octet-stream', ...APPIMAGE_TYPES,
];
const typeIn = (ct, list) => list.some((t) => Gio.content_type_equals(ct, t));
// Scripts that run on a click: a shell script (by content type, matched exactly)
// whose #! line names one of these shells, directly or through /usr/bin/env.
// Every other script opens, Python and JavaScript included.
// shared-mime-info has called it both names; content_type_equals also follows
// the database's aliases.
const SCRIPT_TYPES = ['application/x-shellscript', 'text/x-shellscript'];
const SHELLS = new Set(['sh', 'bash', 'dash', 'zsh', 'fish']);
const SHELL_DIRS = new Set(['/bin', '/usr/bin', '/usr/local/bin']);
// Bytes read from a file before deciding to run it: an ELF header and its
// program headers (isElf).
const HEAD_BYTES = ELF_READ_BYTES;
// The kernel reads a #! line from the first 256 bytes (BINPRM_BUF_SIZE), so
// shebangShell looks at exactly those.
const SHEBANG_BYTES = 256;

// The shell a `#!` line in `head` (the file's first bytes) names, or null when
// it names none from SHELLS. "#!/usr/bin/env bash" names bash. The line must
// end with a newline inside `head`: past that the dock would decide on a part
// of the line the kernel reads in full. Any control byte but tab names nothing
// (a CR from Windows line ends would make the kernel look for "/bin/sh\r"),
// and words are split on spaces and tabs only, as the kernel splits them. With
// env, the line must be exactly "env <shell>": the kernel passes everything
// after the interpreter as one argument, so "env bash -x" asks env for a
// program called "bash -x".
export function shebangShell(head) {
    if (!head || head.length < 3 || head[0] !== 0x23 || head[1] !== 0x21) return null;
    let line = '';
    let ended = false;
    for (let i = 2; i < Math.min(head.length, SHEBANG_BYTES); i++) {
        const b = head[i];
        if (b === 0x0a) {
            ended = true;
            break;
        }
        if ((b !== 0x09 && b < 0x20) || b > 0x7e) return null;
        line += String.fromCharCode(b);
    }
    if (!ended) return null;
    const words = line.split(/[ \t]+/).filter((w) => w.length > 0);
    const base = (p) => {
        const i = p.lastIndexOf('/');
        return i > 0 && SHELL_DIRS.has(p.slice(0, i)) ? p.slice(i + 1) : null;
    };
    let name = base(words[0] || '');
    if (name === 'env') {
        if (words.length !== 2) return null;
        name = words[1];
    }
    return name && SHELLS.has(name) ? name : null;
}

// What clicking a file pin does, from what the file is:
//   'open'            open it with its default app (folders: the file manager)
//   'run'             run it
//   'not-executable'  an AppImage without the exec bit. It is never made
//                     executable for the user; the caller says so instead.
//   'not-a-program'   named or typed as an AppImage, but not an ELF program
//   'other-machine'   an AppImage built for another kind of computer (a valid
//                     ELF program of another class or architecture)
//   'unsupported'     not a regular file or a folder (a FIFO, a socket, a device)
// Only a regular file with the exec bit runs, and only when its first bytes
// (`head`, of a file of `size` bytes) are the header of an ELF program for this
// machine (isElf, and a program's content type, ELF_TYPES), or a #! line naming
// a shell (see
// shebangShell, for a file whose content type is a shell script). The content
// type alone never decides: GIO counts JSON, JavaScript and Python as
// executables, and every file on a FAT or NTFS drive has the exec bit. A file
// the kernel can't execute is run by /bin/sh (execvp's ENOEXEC fallback), so an
// ELF program is only ever started through the Core (runFileOnCore), whose exec
// has no such fallback. Everything else opens.
export function fileAction({ fileType, contentType = '', canExecute = false, name = '', head = null, size = NaN }) {
    if (fileType === Gio.FileType.DIRECTORY) return 'open';
    if (fileType !== Gio.FileType.REGULAR) return 'unsupported';
    const ct = contentType || 'application/octet-stream';
    const appImage = APPIMAGE_TYPES.includes(ct) || isAppImageName(name);
    const elf = isElf(head, size) && typeIn(ct, ELF_TYPES);
    if (appImage) {
        if (!canExecute) return 'not-executable';
        if (elf) return 'run';
        return !isElf(head, size) && elfHeader(head, size) && hostElfHeader() ? 'other-machine' : 'not-a-program';
    }
    if (!canExecute) return 'open';
    if (elf) return 'run';
    if (typeIn(ct, SCRIPT_TYPES) && shebangShell(head)) return 'run';
    return 'open';
}

// Whether fileAction needs the file's first bytes: only for a regular file it
// could run. Nothing else is read, so a FIFO or a document is never opened here.
export function needsHead({ fileType, canExecute = false }) {
    return fileType === Gio.FileType.REGULAR && canExecute;
}

// Read up to HEAD_BYTES from the start of `file` (a Gio.File) without blocking
// the main loop; `done` gets a Uint8Array, or null when it can't be read.
// The caller checks the file is regular first (needsHead).
export function readHead(file, cancellable, done) {
    readStartAsync(file, HEAD_BYTES, cancellable).then(done);
}

// Whether an enabled bar in the config in use holds the pinned dock, so a pin
// made from outside the bar has somewhere to show. The config is found the way
// the bar finds it (workspace-theme/config-path.js). One that can't be read counts as
// yes: offering the item beats hiding it over a parse error.
export function dockConfigured(path = resolveConfigPath()) {
    if (!path) return true;
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) return true;
        const cfg = JSON.parse(new TextDecoder().decode(bytes));
        const bars = Array.isArray(cfg?.bars) ? cfg.bars : [];
        return bars.some((bar) => bar && bar.enabled !== false
            && Array.isArray(bar.items)
            && bar.items.some((it) => it?.uuid === DOCK_UUID && it.enabled !== false));
    } catch (e) {
        return true;
    }
}
