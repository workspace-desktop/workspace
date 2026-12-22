// Shared app discovery + launch-on-Core helpers, extracted from the-launcher so the
// app GRID (m0/the-grid) sees the exact same world: native .desktop apps, Flatpak and
// Snap (all export .desktop into XDG_DATA_DIRS, so Gio.AppInfo covers them) PLUS
// AppImages dropped in ~/Applications (no .desktop — scanned directly).
//
// Every entry: { id, name, kind, icon, mtime, launch() } —
//   id     stable across runs ("desktop:<desktop-file-id>" / "appimage:<path>"),
//          what the grid persists in its custom order + folders
//   icon   a Gio.Icon or null (AppImages get no lookup; callers pick a fallback)
//   mtime  unix seconds of the .desktop file / AppImage (newest/oldest sorts)

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { ExecError, isScriptFlag, parseExec } from './exec-line.js';

// Classify by how the .desktop's command launches it (for labels only).
export function classify(commandline) {
    if (!commandline) return 'app';
    if (commandline.includes('flatpak run')) return 'flatpak';
    if (commandline.includes('snap run') || commandline.includes('/snap/')) return 'snap';
    return 'native';
}

// Markers a starter sets next to a default it chose, so the value can be told
// apart from the user's own setting of the same variable:
// - THESHELL_DEFAULT_GLIBC_TUNABLES=1: GLIBC_TUNABLES holds the shell default,
//   whose arena_max=2 suits GJS daemons but would throttle multithreaded apps.
// - THESHELL_DEFAULT_GSK_RENDERER=<name>: GSK_RENDERER=<name> is the shell's
//   choice, not one to force onto launched apps.
const DEFAULT_TUNABLES_MARKER = 'THESHELL_DEFAULT_GLIBC_TUNABLES';
const DEFAULT_GSK_MARKER = 'THESHELL_DEFAULT_GSK_RENDERER';

// The environment for a launched app: the gtk4-layer-shell shim stripped from
// LD_PRELOAD (it drags GTK4 into GTK2/3 apps and crashes them), the markers
// always removed, and a variable removed only when its marker says the shell
// set it. Everything else (the Core's WAYLAND_DISPLAY!) stays untouched.
export function sanitizeChildEnv(environ) {
    const value = (name) => {
        const e = environ.find((x) => x.startsWith(`${name}=`));
        return e === undefined ? null : e.slice(name.length + 1);
    };
    const stripTunables = value(DEFAULT_TUNABLES_MARKER) === '1';
    const defaultGsk = value(DEFAULT_GSK_MARKER);
    return environ
        .map((e) => {
            if (e.startsWith(`${DEFAULT_TUNABLES_MARKER}=`) || e.startsWith(`${DEFAULT_GSK_MARKER}=`)) {
                return null;
            }
            if (stripTunables && e.startsWith('GLIBC_TUNABLES=')) return null;
            if (defaultGsk && e === `GSK_RENDERER=${defaultGsk}`) return null;
            if (!e.startsWith('LD_PRELOAD=')) return e;
            const kept = e
                .slice('LD_PRELOAD='.length)
                .split(/[\s:]+/)
                .filter((p) => p && !p.includes('libgtk4-layer-shell'));
            return kept.length ? `LD_PRELOAD=${kept.join(':')}` : null;
        })
        .filter((e) => e !== null);
}

export function childEnv() {
    return sanitizeChildEnv(GLib.get_environ());
}

// Start a program whose output the shell reads, without the shell's own
// environment. `flags` are Gio.SubprocessFlags.
export function pipedProcess(argv, flags) {
    const launcher = new Gio.SubprocessLauncher({ flags });
    launcher.set_environ(childEnv());
    return launcher.spawnv(argv);
}

// Reap a spawned child (DO_NOT_REAP_CHILD) so it can't linger as a zombie in a
// long-lived resident process.
export function reap(pid) {
    GLib.child_watch_add(GLib.PRIORITY_DEFAULT, pid, (p) => GLib.spawn_close_pid(p));
}

// Launch a .desktop app by spawning its Exec line DIRECTLY, inheriting this process's
// environment (hence the Core's WAYLAND_DISPLAY). Gio.AppInfo.launch() is avoided:
// for DBus-activatable apps it hands the launch to the host session/systemd, which
// starts them with the HOST's WAYLAND_DISPLAY. Throws on a bad Exec or spawn failure.
// `paths` (optional) substitute the spec's file/URL field codes — %f/%F as quoted
// paths, %u/%U as quoted URIs — so a handler app opens the given files (used by the
// desktop icons; the launcher itself always launches bare). `uris` (optional) are
// non-file URIs for %u/%U, for a scheme handler (a browser for https:).
// Returns the launched process's pid when the launch gave one (a direct spawn, or a
// GIO launch that forked), else 0: a DBus activation hands the app to the session.
// When the app starts once per file, that is the first one's pid.
// `ctx`, when given, is the caller's launch context (a GdkAppLaunchContext from the
// placeholder): the GIO paths launch through it, so a DBus activation carries the
// token that context minted rather than none.
export function spawnOnCore(info, paths = [], uris = [], extraEnv = [], launchCtx = null) {
    // Terminal=true (btop, vim, a game's console launcher): the entry wants a
    // terminal around its command, and only GIO knows the user's terminal and how
    // to wrap for it. Launch through GIO then — with the layer-shell preload
    // stripped through the launch context, which is what the direct spawn does.
    // Terminal entries are never DBus-activated (GIO spawns the terminal itself),
    // so the host-display half does not apply; app.slice is the one thing this
    // path forgoes.
    if (typeof info.get_boolean === 'function' && info.get_boolean('Terminal')) {
        const ctx = launchContext(extraEnv, launchCtx);
        const files = paths.map((p) => Gio.File.new_for_path(p));
        log(`spawnOnCore: ${info.get_id() || '?'} -> a terminal (Terminal=true)`);
        const ok = uris.length ? info.launch_uris(uris, ctx) : info.launch(files, ctx);
        if (!ok) throw new Error(`launch failed for ${info.get_id()}`);
        return ctx._launchedPid || 0;
    }
    const cmd = info.get_commandline();
    // DBusActivatable entries may legitimately omit Exec — fall back to launch()
    // (may open on the host, but launching beats refusing).
    if (!cmd) {
        const files = paths.map((p) => Gio.File.new_for_path(p));
        const ctx = launchContext(extraEnv, launchCtx);
        if (uris.length) {
            if (!info.launch_uris(uris, ctx)) throw new Error(`launch failed for ${info.get_id()}`);
            return ctx._launchedPid || 0;
        }
        if (!info.launch(files, ctx)) throw new Error(`launch failed for ${info.get_id()}`);
        return ctx._launchedPid || 0;
    }
    // Split Exec into argv per the Desktop Entry spec and expand its field codes
    // one argument at a time (exec-line.js; the-core's launch uses the same
    // rules). Paths fill %f/%F; %u/%U get them as file:// URIs plus any `uris`.
    // Every value becomes its own argv element and no shell runs, so a file
    // name like `$(rm -rf ~)` stays a file name.
    const icon = info.get_icon();
    const iconName =
        icon instanceof Gio.ThemedIcon ? icon.get_names()[0]
        : icon instanceof Gio.FileIcon ? icon.get_file().get_path()
        : null;
    const desktopPath = typeof info.get_filename === 'function' ? info.get_filename() : null;
    const fileUris = paths.map((p) => Gio.File.new_for_path(p).get_uri());
    // get_commandline() comes from GKeyFile, which already undid the string
    // escapes, so parseExec gets the value as is.
    const parse = (files, urls) => {
        try {
            return parseExec(cmd, {
                files,
                urls,
                icon: iconName,
                name: info.get_name(),
                location: desktopPath,
            });
        } catch (e) {
            if (e instanceof ExecError) throw new Error(`unparseable Exec for ${info.get_id() || '?'}: ${e.message}`);
            throw e;
        }
    };
    const parsed = parse(paths, [...fileUris, ...uris]);
    let argvs = [parsed.argv];
    if (!parsed.targets && (paths.length || uris.length)) {
        // An Exec with no file/URL field code still gets what it was asked to
        // open, appended. That is GIO's rule (`Exec=gedit` opens the file
        // handed to it). URIs as given when there are any, else the paths.
        // A line that ends in `-c` (`sh -c`, `sh -c"%f"`) gets an empty script
        // first, so a file name never becomes the shell's script.
        if (isScriptFlag(parsed.argv.at(-1))) parsed.argv.push('');
        parsed.argv.push(...(uris.length ? [...fileUris, ...uris] : paths));
    } else if (parsed.perTarget && paths.length + uris.length > 1) {
        // %f and %u take one item, so the app starts once per item, as GIO
        // does, instead of opening only the first.
        argvs = [
            ...paths.map((p, i) => parse([p], [fileUris[i]]).argv),
            ...uris.map((u) => parse([], [u]).argv),
        ];
    }
    // Path= is the directory the entry asked to start in (GIO honoured it too).
    // One that is relative, missing or not a directory is ignored, as the-core
    // does: the app still starts, from our directory, instead of failing.
    const path = typeof info.get_string === 'function' ? info.get_string('Path') : null;
    const workDir = path && GLib.path_is_absolute(path) && GLib.file_test(path, GLib.FileTest.IS_DIR)
        ? path : null;
    let pid = 0;
    for (const argv of argvs) {
        const p = spawnArgvOnCore(argv, info.get_id() || '?', workDir, extraEnv);
        pid ||= p;
    }
    return pid;
}

// Spawn an argv the way spawnOnCore does — the layer-shell preload stripped, into
// app.slice under a systemd session, stdio detached, one log line — for a caller
// that has a command rather than a .desktop entry (a pinned AppImage, a script
// widget's action). `label` names the launch in the log line; `workDir` is the
// working directory (a .desktop entry's Path=), or null for ours. Returns the
// spawned pid (under app.slice that is systemd-run, the app's parent), or 0.
// A GIO launch context carrying the same environment the direct spawn uses: the
// layer-shell preload stripped and `extraEnv` applied. `base` is a caller's own
// context to prepare instead of a fresh one.
export function launchContext(extraEnv = [], base = null) {
    const ctx = base instanceof Gio.AppLaunchContext ? base : new Gio.AppLaunchContext();
    // GIO reports the pid of a process it forked itself; a DBus activation
    // reports none. The placeholder ties its app id fallback to this pid.
    ctx._launchedPid = 0;
    ctx.connect('launched', (c, _info, platformData) => {
        try {
            const pd = platformData.deep_unpack();
            const raw = pd.pid;
            const pid = raw && typeof raw.deep_unpack === 'function' ? raw.deep_unpack() : raw;
            if (Number.isInteger(pid) && pid > 0) c._launchedPid = pid;
        } catch (e) { /* no pid in the launch data */ }
    });
    const env = childEnv();
    const preload = env.find((e) => e.startsWith('LD_PRELOAD='));
    if (preload) ctx.setenv('LD_PRELOAD', preload.slice('LD_PRELOAD='.length));
    else ctx.unsetenv('LD_PRELOAD');
    // The same rules as sanitizeChildEnv, applied to the context's own copy.
    const kept = new Set(env.map((e) => e.slice(0, e.indexOf('='))));
    for (const name of [DEFAULT_TUNABLES_MARKER, DEFAULT_GSK_MARKER, 'GLIBC_TUNABLES', 'GSK_RENDERER']) {
        if (!kept.has(name)) ctx.unsetenv(name);
    }
    for (const e of Array.isArray(extraEnv) ? extraEnv : []) {
        if (typeof e !== 'string' || !e.includes('=')) continue;
        const i = e.indexOf('=');
        ctx.setenv(e.slice(0, i), e.slice(i + 1));
    }
    return ctx;
}

// The child environment with `extraEnv` (`NAME=value` strings) added, replacing
// any variable of the same name: the placeholder passes the launch's
// xdg-activation token this way.
export function withExtraEnv(extraEnv = []) {
    const extra = Array.isArray(extraEnv) ? extraEnv.filter((e) => typeof e === 'string' && e.includes('=')) : [];
    const names = new Set(extra.map((e) => e.slice(0, e.indexOf('='))));
    return [...childEnv().filter((e) => !names.has(e.slice(0, e.indexOf('=')))), ...extra];
}

export function spawnArgvOnCore(argv, label = argv[0] || '?', workDir = null, extraEnv = []) {
    // APP SURVIVAL: under a systemd session, launch into a transient app.slice
    // scope so the app lives OUTSIDE the compositor's control-group and a
    // compositor crash+restart can't SIGKILL it (mirrors the-core's launch).
    const launchArgv = appSliceArgv(argv);
    // One line per launch. The app's OWN output is detached to /dev/null (an inherited
    // fd on the shared session.log is what let OBS write 5 GB into it), which means a
    // launch that starts and immediately dies leaves no trace at all — today that cost
    // real debugging time. This is the breadcrumb: bounded at one line per user action,
    // and it records the resolved command, so "did it even try, and with what?" is
    // answerable from session.log.
    //
    // The executable and an ARGUMENT COUNT, not the arguments. %f/%F/%u/%U expand to the
    // files and URIs the user is opening, and session.log is a long-lived file that gets
    // read, pasted into bug reports and shipped around — "did it even try, and with what
    // program" is what this has to answer, and it does not need the names of somebody's
    // documents to answer it.
    // The app's own program, not the systemd-run or setsid wrapper in front of it.
    log(
        `spawnOnCore: ${label} -> ${argv[0] || '?'}`
        + ` (${Math.max(0, argv.length - 1)} arg(s))`
    );
    // Detach the app's stdio from ours (mirrors the-core's launch). Every shell
    // component writes to the session's single session.log, so an app that inherits
    // our stdout/stderr logs into it for its whole life — and under app.slice that
    // outlives the compositor. One chatty app can fill the disk (OBS wrote 5.0 GB of
    // v4l2 errors there in an evening), and a full disk is a session that won't start.
    const [ok, pid] = GLib.spawn_async(
        workDir,
        launchArgv,
        withExtraEnv(extraEnv),
        GLib.SpawnFlags.SEARCH_PATH
            | GLib.SpawnFlags.STDOUT_TO_DEV_NULL
            | GLib.SpawnFlags.STDERR_TO_DEV_NULL,
        null
    );
    if (!ok || !Number.isInteger(pid) || pid <= 0) return 0;
    if (!usesAppSlice()) recordLaunchedApp(pid);
    return pid;
}

// Open a file or URI with its default handler, ON the Core: the handler is
// resolved here and spawned through spawnOnCore, because
// Gio.AppInfo.launch_default_for_uri() inherits this process's LD_PRELOAD (the
// layer-shell shim, fatal to GTK2/3 apps) and can DBus-activate the handler on the
// HOST session when nested. Falls back to GIO when no handler is registered —
// launching beats refusing. Throws when nothing can open it.
// `contentType`, when the caller already knows it (a recent-files entry carries
// its MIME type), skips the file query: that query is synchronous, and a file on
// a hung network mount would freeze the caller's main loop.
export function openUriOnCore(uri, { contentType = null } = {}) {
    const file = Gio.File.new_for_uri(uri);
    if (file.get_path() !== null) {
        const path = file.get_path();
        // A file that is gone or unreadable (a stale recent, a deleted pin) has no
        // content type to ask for; the GIO fallback below gets to say so.
        let handler = null;
        try {
            const type = typeof contentType === 'string' && contentType !== ''
                ? contentType
                : file.query_info('standard::content-type', Gio.FileQueryInfoFlags.NONE, null).get_content_type();
            handler = Gio.AppInfo.get_default_for_type(type, false);
        } catch (e) {
            handler = null;
        }
        if (handler) {
            spawnOnCore(handler, [path]);
            return;
        }
        // The caller knew the type to keep this off a synchronous file query; the
        // GIO fallback below would query the file anyway.
        if (typeof contentType === 'string' && contentType !== '') throw new Error(`nothing opens ${uri}`);
    } else {
        const scheme = GLib.uri_parse_scheme(uri);
        const handler = scheme ? Gio.AppInfo.get_default_for_uri_scheme(scheme) : null;
        if (handler) {
            spawnOnCore(handler, [], [uri]);
            return;
        }
    }
    if (!Gio.AppInfo.launch_default_for_uri(uri, launchContext())) throw new Error(`nothing opens ${uri}`);
}

// Prefix argv with `systemd-run --user --scope --slice=app.slice` when the
// session is systemd-managed (THESHELL_APP_SLICE=1) and systemd-run exists.
// Otherwise (nested / dev-supervisor path) prefix `setsid` when it exists: the
// dev supervisor restarts a component by killing its whole process group, and
// an app left in the bar's or wallpaper's group would die with it. A freshly
// spawned child is never a group leader, so setsid execs in place and the pid
// the caller gets back is still the app's.
// The dev supervisor still stops these apps at shutdown: see recordLaunchedApp.
export function appSliceArgv(argv) {
    if (!usesAppSlice()) {
        return GLib.find_program_in_path('setsid') ? ['setsid', '--', ...argv] : argv;
    }
    return ['systemd-run', '--user', '--scope', '--quiet', '--collect',
        '--slice=app.slice',
        // Reaped on logout (BindsTo the session), untouched by a compositor
        // restart (lives in app.slice, not the compositor cgroup).
        '--property=After=workspace-session.target',
        '--property=BindsTo=workspace-session.target',
        '--', ...argv];
}

// Whether launches go into app.slice (a systemd session with systemd-run).
export function usesAppSlice() {
    return GLib.getenv('THESHELL_APP_SLICE') === '1' && GLib.find_program_in_path('systemd-run') !== null;
}

// Field 22 of /proc/<pid>/stat: the start time in clock ticks since boot, as a
// string, or null when the process is gone. Fields are counted after the last
// ')', because the command name may hold spaces and parentheses.
export function procStartTime(pid) {
    if (!Number.isInteger(pid) || pid <= 0) return null;
    try {
        const [ok, bytes] = GLib.file_get_contents(`/proc/${pid}/stat`);
        if (!ok) return null;
        const text = new TextDecoder().decode(bytes);
        const fields = text.slice(text.lastIndexOf(')') + 2).trim().split(' ');
        const start = fields[19]; // fields[0] is field 3
        return start && /^[0-9]+$/.test(start) ? start : null;
    } catch (e) {
        return null;
    }
}

// Record a launched app for the dev supervisor, which exports
// THESHELL_APP_PIDS_FILE. Without app.slice the app runs in a session of its
// own, outside the process groups the supervisor kills at shutdown, so the
// supervisor reads "<pid> <starttime>" lines from this file and stops each app
// whose start time still matches (m0/session/lib/dev-app-pids.sh). The file is
// created private (0600); each record is one short append. Returns whether a
// line was written. Never throws: a launch must not fail over bookkeeping.
export function recordLaunchedApp(pid, file = GLib.getenv('THESHELL_APP_PIDS_FILE')) {
    if (!file || !GLib.path_is_absolute(file)) return false;
    const start = procStartTime(pid);
    if (start === null) return false; // already gone: nothing to stop later
    try {
        const stream = Gio.File.new_for_path(file).append_to(Gio.FileCreateFlags.PRIVATE, null);
        try {
            stream.write_all(new TextEncoder().encode(`${pid} ${start}\n`), null);
        } finally {
            stream.close(null);
        }
        return true;
    } catch (e) {
        logError(e, 'apps: could not record a launched app for the supervisor');
        return false;
    }
}

// mtime (unix seconds) of a path, or 0 when unreadable — sorts degrade, never throw.
function mtimeOf(path) {
    if (!path) return 0;
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'time::modified',
            Gio.FileQueryInfoFlags.NONE,
            null
        );
        return info.get_attribute_uint64('time::modified');
    } catch (e) {
        return 0;
    }
}

// All XDG-visible apps + AppImages. Sorted A→Z by default (the launcher's list
// behaviour); the grid re-sorts per its mode.
export function discoverApps() {
    const apps = [];

    for (const info of Gio.AppInfo.get_all()) {
        if (!info.should_show()) continue; // honours NoDisplay / Hidden / OnlyShowIn
        const cmd = info.get_commandline();
        const desktopPath = typeof info.get_filename === 'function' ? info.get_filename() : null;
        apps.push({
            id: `desktop:${info.get_id()}`,
            name: info.get_name() || info.get_id(),
            kind: classify(cmd),
            icon: info.get_icon(),
            mtime: mtimeOf(desktopPath),
            info,
            launch: (extraEnv = [], ctx = null) => spawnOnCore(info, [], [], extraEnv, ctx),
        });
    }

    // Degrade gracefully on an unreadable ~/Applications: keep the XDG apps.
    try {
        scanAppImages(apps);
    } catch (e) {
        logError(e, 'apps: AppImage scan failed; listing XDG apps only');
    }

    // De-dupe by name+kind (a native and a Flatpak build of the same app both stay).
    const seen = new Set();
    return apps
        .filter((a) => {
            const key = `${a.name}\0${a.kind}`;
            return seen.has(key) ? false : (seen.add(key), true);
        })
        .sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
}

// Append AppImages found in ~/Applications. Throws on an unreadable dir; the caller
// treats that as "no AppImages".
export function scanAppImages(apps) {
    const home = GLib.get_home_dir();
    const appsDir = Gio.File.new_for_path(`${home}/Applications`);
    if (!appsDir.query_exists(null)) return;
    const en = appsDir.enumerate_children(
        'standard::name,standard::type',
        Gio.FileQueryInfoFlags.NONE,
        null
    );
    try {
        let fi;
        while ((fi = en.next_file(null)) !== null) {
            if (fi.get_file_type() === Gio.FileType.DIRECTORY) continue;
            const name = fi.get_name();
            // Only actual AppImages — not every executable in the folder.
            if (!name.toLowerCase().endsWith('.appimage')) continue;
            const path = `${home}/Applications/${name}`;
            apps.push({
                id: `appimage:${path}`,
                name: name.replace(/\.AppImage$/i, ''),
                kind: 'appimage',
                icon: null, // no icon source without unpacking; callers use a fallback
                mtime: mtimeOf(path),
                launch: (extraEnv = []) => {
                    // chmod synchronously and CHECK it, so a failure throws here and
                    // the caller keeps its UI open instead of closing on a no-op.
                    const [, , , status] = GLib.spawn_sync(
                        null,
                        ['chmod', '+x', path],
                        childEnv(),
                        GLib.SpawnFlags.SEARCH_PATH,
                        null
                    );
                    GLib.spawn_check_exit_status(status);
                    // APP SURVIVAL: same app.slice wrap as the .desktop path — without
                    // it an AppImage stays a descendant of this launcher inside the
                    // compositor's cgroup and dies with a compositor crash/restart
                    // (Greptile on PR #160). Under systemd-run the returned pid is
                    // systemd-run itself (it waits for the scope); reap() still
                    // applies — it exits with the app and must not linger as a zombie.
                    const [, pid] = GLib.spawn_async(
                        null,
                        appSliceArgv([path]),
                        withExtraEnv(extraEnv),
                        // Detached stdio, same reason as the .desktop path above: an
                        // AppImage is a user app wrapped in app.slice, so an inherited
                        // fd on session.log outlives the compositor and grows forever.
                        GLib.SpawnFlags.DO_NOT_REAP_CHILD
                            | GLib.SpawnFlags.SEARCH_PATH
                            | GLib.SpawnFlags.STDOUT_TO_DEV_NULL
                            | GLib.SpawnFlags.STDERR_TO_DEV_NULL,
                        null
                    );
                    reap(pid); // no zombies in a resident process
                    if (!usesAppSlice()) recordLaunchedApp(pid);
                    return Number.isInteger(pid) && pid > 0 ? pid : 0;
                },
            });
        }
    } finally {
        try {
            en.close(null); // don't leak the dir fd
        } catch (e) {
            logError(e, 'apps: closing AppImage dir enumerator failed');
        }
    }
}
