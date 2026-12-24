// Who may read notification history and flip Do Not Disturb.
//
// org.freedesktop.Notifications is a PUBLIC name: any app that can post a
// notification can call every method on it, and Flatpak grants
// `--talk-name=org.freedesktop.Notifications` to a large share of apps. The
// shell's own interface (history with message previews and 2FA codes, DND,
// clear-all) is therefore served on a separate name AND checks who is asking:
// the caller must be a real gjs interpreter running one of the shell's own
// scripts — the rule the Core applies to privileged bus calls
// (workspace-core/src/authz.rs), restated here because this daemon has no Core-side
// helper to hand the question to.
//
// Fails CLOSED: any read error (the caller exited, /proc unavailable) denies.
//
// What this is NOT: a defence against a same-user, unsandboxed process. Such a
// process can run bar.js itself (with LD_PRELOAD, or after editing the user-
// owned install), ptrace the real bar, or alias its own script's path to bar.js
// after gjs has loaded it — the path is what identifies the script here, read at
// call time, since the kernel does not say which file an interpreter read. That
// is the Core's threat model too (authz.rs: a same-user process "could
// ptrace/LD_PRELOAD anything anyway"). What this DOES stop is every caller that
// cannot do those things: a Flatpak or other sandbox granted the fd.o name, and
// any app that simply asks — which is the whole population the history was
// exposed to.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
// The shell tree this daemon is part of: the installed prefix under a session
// (the unit exports WORKSPACE_ROOT), the checkout under the dev supervisor. The
// bar and the settings app live in the same tree.
const ROOT = GLib.getenv('WORKSPACE_ROOT') || GLib.build_filenamev([SELF_DIR, '..']);
const SHELL_SCRIPTS = [
    GLib.build_filenamev([ROOT, 'workspace-bar', 'bar.js']),
    GLib.build_filenamev([ROOT, 'workspace-settings', 'settings.js']),
    // The search turns Do Not Disturb on and off: the launcher by itself, the
    // overview through run-action.js.
    GLib.build_filenamev([ROOT, 'workspace-launcher', 'launcher.js']),
    GLib.build_filenamev([ROOT, 'workspace-search', 'run-action.js']),
];

// How much of a caller's command line is worth reading. Real components use a
// few hundred bytes; an unknown peer must not make this daemon buffer ARG_MAX.
const MAX_CMDLINE_BYTES = 64 * 1024;

// [device, inode] of a file — an identity a renamed copy cannot fake. Read at
// CHECK time, never cached: the installer replaces the shell tree by rename, so
// a bar restarted onto a freshly installed bar.js must match without this
// daemon restarting too.
function fileIdentity(path) {
    try {
        const info = Gio.File.new_for_path(path)
            .query_info('unix::device,unix::inode', Gio.FileQueryInfoFlags.NONE, null);
        return [info.get_attribute_uint32('unix::device'), info.get_attribute_uint64('unix::inode')];
    } catch (e) {
        return null;
    }
}

const sameFile = (a, b) => !!a && !!b && a[0] === b[0] && a[1] === b[1];

// The gjs binaries a shell component could be running under: PATH plus the
// standard dirs, so a thin PATH in this daemon's unit still finds /usr/bin/gjs
// — and this daemon's OWN interpreter. A package upgrade replaces /usr/bin/gjs
// under a running session; the bar and the settings app keep executing the old
// inode, which no path on disk names any more, but /proc/self/exe still does
// (the shell's components are all started with the same gjs).
const INTERPRETER_PATHS = ['/usr/bin/gjs', '/usr/local/bin/gjs', '/bin/gjs'];
function interpreterPaths() {
    const paths = new Set(INTERPRETER_PATHS);
    const onPath = GLib.find_program_in_path('gjs');
    if (onPath) paths.add(onPath);
    return [...paths];
}
function interpreterIdentities() {
    return ['/proc/self/exe', ...interpreterPaths()].map(fileIdentity).filter(Boolean);
}

// The one case the identities above miss: a gjs upgrade happened, the bar still
// runs the OLD inode, and this daemon has since restarted onto the new one — so
// no path on disk and not /proc/self/exe names the bar's interpreter any more.
// The kernel still records where it was exec'd from (/proc/<pid>/exe reads
// "/usr/bin/gjs (deleted)"), and the retired inode is still there to stat: a
// known gjs path, root-owned and write-protected, is a gjs a package manager
// installed — something a same-user process cannot produce.
function isRetiredInterpreter(pid) {
    try {
        const target = GLib.file_read_link(`/proc/${pid}/exe`).replace(/ \(deleted\)$/, '');
        if (!interpreterPaths().includes(target)) return false;
        const info = Gio.File.new_for_path(`/proc/${pid}/exe`)
            .query_info('unix::uid,unix::mode', Gio.FileQueryInfoFlags.NONE, null);
        return info.get_attribute_uint32('unix::uid') === 0
            && (info.get_attribute_uint32('unix::mode') & 0o022) === 0;
    } catch (e) {
        return false;
    }
}

// A D-Bus sender (unique name) → its host PID, from the daemon.
function senderPid(sender) {
    try {
        const reply = Gio.DBus.session.call_sync(
            'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
            'GetConnectionUnixProcessID', new GLib.Variant('(s)', [sender]), null,
            Gio.DBusCallFlags.NONE, -1, null);
        return reply.deep_unpack()[0];
    } catch (e) {
        return null;
    }
}

function cmdline(pid) {
    try {
        const [ok, bytes] = GLib.file_get_contents(`/proc/${pid}/cmdline`);
        if (!ok || bytes.length > MAX_CMDLINE_BYTES) return null;
        return new TextDecoder().decode(bytes).split('\0').filter((a) => a.length > 0);
    } catch (e) {
        return null;
    }
}

// The script of a `gjs -m <script> [args...]` invocation. STRICT shape, as in
// the Core: `-m` must be argv[1] and the script argv[2]. gjs runs the FIRST
// positional argument, so accepting `-m` anywhere later would bless a dummy
// path while a different script actually executes (`gjs evil.js -m bar.js`).
function scriptIdentity(pid, argv) {
    if (argv.length < 3 || argv[1] !== '-m') return null;
    const script = argv[2];
    // A relative script resolves against the CALLER's cwd, through the magic
    // link the kernel keeps for it.
    const path = GLib.path_is_absolute(script) ? script : `/proc/${pid}/cwd/${script}`;
    return fileIdentity(path);
}

// Is the sender one of the shell's own components?
export function isShellCaller(sender) {
    const pid = senderPid(sender);
    if (!pid) return false;
    // Caller-INDEPENDENT identity first: only a process already known to be a
    // real gjs earns the argv resolution below, which stats a path it chose.
    const exe = fileIdentity(`/proc/${pid}/exe`);
    if (!exe) return false;
    if (!interpreterIdentities().some((id) => sameFile(id, exe)) && !isRetiredInterpreter(pid)) {
        return false;
    }
    const argv = cmdline(pid);
    if (!argv) return false;
    const script = scriptIdentity(pid, argv);
    if (!script) return false;
    return SHELL_SCRIPTS.some((p) => sameFile(fileIdentity(p), script));
}

// For tests and the log line: the paths this daemon would accept.
export const shellScripts = () => [...SHELL_SCRIPTS];
