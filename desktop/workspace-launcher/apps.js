// Shared app discovery + launch-on-Core helpers, extracted from workspace-launcher so the
// app GRID (desktop/workspace-grid) sees the exact same world: native .desktop apps, Flatpak and
// Snap (all export .desktop into XDG_DATA_DIRS, so Gio.AppInfo covers them) PLUS
// AppImages in ~/Applications, ~/AppImages and ~/.local/bin (no .desktop, scanned
// directly; see appImageDirs).
//
// Every entry: { id, name, kind, icon, mtime, launch() } —
//   id     stable across runs ("desktop:<desktop-file-id>" / "appimage:<path>"),
//          what the grid persists in its custom order + folders
//   icon   a Gio.Icon or null (AppImages get a generic one; callers pick a fallback for null)
//   mtime  unix seconds of the .desktop file / AppImage (newest/oldest sorts)

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { desktopAppIcon } from '../workspace-theme/accent-icons.js';
import { searchFields } from './app-search.js';
import { ExecError, isScriptFlag, parseExec } from './exec-line.js';
import { newLog, reportFailure, watchLaunch } from './launch-log.js';

// Classify by how the .desktop's command launches it (for labels only).
export function classify(commandline) {
    if (!commandline) return 'app';
    if (commandline.includes('flatpak run')) return 'flatpak';
    if (commandline.includes('snap run') || commandline.includes('/snap/')) return 'snap';
    // AppImageLauncher and Gear Lever write entries whose Exec is the AppImage.
    if (/\.appimage(?:["'\s]|$)/i.test(commandline)) return 'appimage';
    return 'native';
}

// Markers a starter sets next to a default it chose, so the value can be told
// apart from the user's own setting of the same variable:
// - WORKSPACE_DEFAULT_GLIBC_TUNABLES=1: GLIBC_TUNABLES holds the shell default,
//   whose arena_max=2 suits GJS daemons but would throttle multithreaded apps.
// - WORKSPACE_DEFAULT_GSK_RENDERER=<name>: GSK_RENDERER=<name> is the shell's
//   choice (cairo for static surfaces), not one to force onto launched apps.
const DEFAULT_TUNABLES_MARKER = 'WORKSPACE_DEFAULT_GLIBC_TUNABLES';
const DEFAULT_GSK_MARKER = 'WORKSPACE_DEFAULT_GSK_RENDERER';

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

// The screen a launch came from. The Core opens a launched app's windows on
// that screen for a few seconds (Core1.NoteLaunch) instead of the one under the
// pointer. That matters for a launch typed into the launcher or the app grid
// while the pointer rests on another screen. Only shell components may tell the
// Core, so a process turns the report on with reportLaunchScreens().
let reportLaunches = false;
// The connector name of the screen the launch under way came from, set by
// launchingFrom(). null tells the Core to take the screen under the pointer when
// the report arrives, which is right for a click on a bar or dock button.
let launchOrigin = null;

export function reportLaunchScreens(on = true) {
    reportLaunches = !!on;
}

// Run `fn`, a launch, as one that came from the screen `widget` is on, and
// return what it returns.
export function launchingFrom(widget, fn) {
    const prev = launchOrigin;
    launchOrigin = connectorOf(widget);
    try {
        return fn();
    } finally {
        launchOrigin = prev;
    }
}

// The connector name (such as "DP-1") of the screen `widget` is shown on, or
// null when it is on none.
function connectorOf(widget) {
    try {
        const surface = widget?.get_native?.()?.get_surface?.();
        if (!surface) return null;
        const monitor = surface.get_display().get_monitor_at_surface(surface);
        const name = monitor?.get_connector?.();
        return typeof name === 'string' && name ? name : null;
    } catch (e) {
        return null;
    }
}

// Tell the Core that process `pid` was launched from screen `connector`. It
// never waits and never throws: without the report the app opens on the screen
// under the pointer.
export function noteLaunch(pid, connector = launchOrigin) {
    if (!reportLaunches || !Number.isInteger(pid) || pid <= 0) return;
    try {
        Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1',
            'NoteLaunch', new GLib.Variant('(us)', [pid, connector || '']), null,
            Gio.DBusCallFlags.NO_AUTO_START, 2000, null, (c, r) => {
                try {
                    c.call_finish(r);
                } catch (e) { /* an older Core, or none */ }
            });
    } catch (e) { /* no session bus */ }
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
    try {
        return launchEntry(info, paths, uris, extraEnv, launchCtx);
    } catch (e) {
        // Nothing to run at all. A command that could not start told the user itself.
        if (!e.reported) tellFailure({ name: info.get_display_name?.() || info.get_name?.() || 'The app', pid: 0, message: e.message });
        throw e;
    }
}

// The user hears about a launch that failed from the Core, or in short from here
// when this program may not ask the Core. Only the Core knows whether the app had
// shown a window, so from here just an app that ended in its first `seconds` counts.
const RIGHT_AWAY_S = 5;
const ASKED_TO_END = [1, 2, 9, 15]; // SIGHUP, SIGINT, SIGKILL, SIGTERM

// A refused launch has no command to retry. Keep the same checks on the next click.
export function refuseLaunch(name, message) {
    tellFailure({ name, pid: 0, message });
}

function tellFailure(failure, seconds = 0) {
    reportFailure(failure, () => {
        if (seconds > RIGHT_AWAY_S || ASKED_TO_END.includes(failure.signal)) return;
        notifyUser(`${failure.name} did not start`,
            failure.message || (failure.signal ? `It was ended by signal ${failure.signal}.` : `It ended right away with exit code ${failure.code}.`));
    });
}

function launchEntry(info, paths, uris, extraEnv, launchCtx) {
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
        noteLaunch(ctx._launchedPid || 0);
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
        } else if (!info.launch(files, ctx)) {
            throw new Error(`launch failed for ${info.get_id()}`);
        }
        noteLaunch(ctx._launchedPid || 0);
        return ctx._launchedPid || 0;
    }
    // Split Exec into argv per the Desktop Entry spec and expand its field codes
    // one argument at a time (exec-line.js; workspace-core's launch uses the same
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
    // One that is relative, missing or not a directory is ignored, as workspace-core
    // does: the app still starts, from our directory, instead of failing.
    const path = typeof info.get_string === 'function' ? info.get_string('Path') : null;
    const workDir = path && GLib.path_is_absolute(path) && GLib.file_test(path, GLib.FileTest.IS_DIR)
        ? path : null;
    let pid = 0;
    for (const argv of argvs) {
        const p = spawnArgvOnCore(argv, info.get_id() || '?', workDir, extraEnv, info.get_display_name?.() || info.get_name?.());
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
// layer-shell preload and the shell's marked defaults stripped, and `extraEnv`
// applied. `base` is a caller's own context to prepare instead of a fresh one.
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
function withExtraEnv(extraEnv = []) {
    const extra = Array.isArray(extraEnv) ? extraEnv.filter((e) => typeof e === 'string' && e.includes('=')) : [];
    const names = new Set(extra.map((e) => e.slice(0, e.indexOf('='))));
    return [...childEnv().filter((e) => !names.has(e.slice(0, e.indexOf('=')))), ...extra];
}

// Settings keeps running, so opening it again only asks the open window to show
// itself. That window got no click, and the Core would judge the request by the
// window in front. So the program that did get the click passes its own activation
// token along, which GTK hands on to the running Settings. The overview closes too,
// because the window would stay behind it. Returns the environment to add.
function forSettings(argv) {
    if (!argv[0]?.endsWith('/workspace-settings/run-settings.sh')) return [];
    // The Core lets the bar, the grid and the launcher do this. Nothing else
    // can be clicked while the overview is open.
    try {
        Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Overview',
            'org.workspacedesktop.Overview1', 'SetState', new GLib.Variant('(ub)', [0, true]), null,
            Gio.DBusCallFlags.NO_AUTO_START, -1, null, (bus, res) => {
                try {
                    bus.call_finish(res);
                } catch (e) { /* no Core, or not allowed */ }
            });
    } catch (e) { /* no session bus: Settings still starts */ }
    try {
        // Looked up here: most programs that import this file have no use for GDK.
        imports.gi.versions.Gdk = '4.0';
        const display = imports.gi.Gdk.Display.get_default();
        const info = Gio.AppInfo.create_from_commandline('true', 'Settings', Gio.AppInfoCreateFlags.NONE);
        const token = display?.get_app_launch_context().get_startup_notify_id(info, []);
        return token ? [`XDG_ACTIVATION_TOKEN=${token}`] : [];
    } catch (e) {
        return [];
    }
}

// `name` is what the user knows the app by, for the notice when it fails to start.
export function spawnArgvOnCore(argv, label = argv[0] || '?', workDir = null, extraEnv = [], name = null) {
    // APP SURVIVAL: under a systemd session, launch into a transient app.slice
    // scope so the app lives OUTSIDE the compositor's control-group and a
    // compositor crash+restart can't SIGKILL it (mirrors workspace-core's launch).
    const launchArgv = appSliceArgv(argv);
    // One line per launch. The app's OWN output goes to a small file in memory
    // (launch-log.js), never to the shared session.log, where an inherited fd let OBS
    // write 5 GB. This is the breadcrumb: bounded at one line per user action,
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
    // Detach the app's stdio from ours (mirrors workspace-core's launch). Every shell
    // component writes to the session's single session.log, so an app that inherits
    // our stdout/stderr logs into it for its whole life — and under app.slice that
    // outlives the compositor. One chatty app can fill the disk (OBS wrote 5.0 GB of
    // v4l2 errors there in an evening), and a full disk is a session that won't start.
    // A command of the user, such as a widget's `playerctl next`, is no app: when
    // it ends with an error, that does not mean that something did not start.
    const command = !name && isScriptFlag(argv[1]);
    const failure = { name: name || GLib.path_get_basename(argv[0] || '?'), argv, dir: workDir ?? '', pid: 0 };
    const out = newLog();
    let pid = 0;
    try {
        const env = withExtraEnv([...extraEnv, ...forSettings(argv)]);
        const flags = GLib.SpawnFlags.SEARCH_PATH | GLib.SpawnFlags.DO_NOT_REAP_CHILD;
        [, pid] = out
            ? GLib.spawn_async_with_fds(workDir, launchArgv, env, flags, null, -1, out.fd, out.fd)
            : GLib.spawn_async(workDir, launchArgv, env,
                flags | GLib.SpawnFlags.STDOUT_TO_DEV_NULL | GLib.SpawnFlags.STDERR_TO_DEV_NULL, null);
    } catch (e) {
        tellFailure({ ...failure, message: e.message });
        e.reported = true;
        throw e;
    } finally {
        out?.close();
    }
    if (!Number.isInteger(pid) || pid <= 0) return 0;
    watchLaunch(pid, (how, seconds) => command || tellFailure({ ...failure, ...how, pid, log: out?.name ?? '' }, seconds));
    if (!usesAppSlice()) recordLaunchedApp(pid);
    noteLaunch(pid);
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
// session is systemd-managed (WORKSPACE_APP_SLICE=1) and systemd-run exists.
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
    return GLib.getenv('WORKSPACE_APP_SLICE') === '1' && GLib.find_program_in_path('systemd-run') !== null;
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
// WORKSPACE_APP_PIDS_FILE. Without app.slice the app runs in a session of its
// own, outside the process groups the supervisor kills at shutdown, so the
// supervisor reads "<pid> <starttime>" lines from this file and stops each app
// whose start time still matches (desktop/session/lib/dev-app-pids.sh). The file is
// created private (0600); each record is one short append. Returns whether a
// line was written. Never throws: a launch must not fail over bookkeeping.
export function recordLaunchedApp(pid, file = GLib.getenv('WORKSPACE_APP_PIDS_FILE')) {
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


// Folders scanned for AppImages, top level only. ~/Applications is where
// AppImageLauncher and most guides put them, ~/AppImages is Gear Lever's default,
// and ~/.local/bin is where single-file tools often go.
export function appImageDirs(home = GLib.get_home_dir()) {
    return ['Applications', 'AppImages', '.local/bin'].map((d) => GLib.build_filenamev([home, d]));
}

// Entries read per folder. The grid and the launcher scan on their main loop, so
// a folder holding 100 000 files must not stall them: past this many entries the
// rest of that folder is skipped.
export const APPIMAGE_SCAN_MAX_ENTRIES = 2000;
// AppImages listed from all folders together.
export const APPIMAGE_MAX = 256;

// Bytes read from the start of a file to check it: the ELF header and the
// program headers that follow it in every normal program. workspace-core reads the
// same (runfile.rs ELF_READ_BYTES).
export const ELF_READ_BYTES = 1024;

// Largest program header table accepted here, the same bound as workspace-core's
// MAX_PHDR_TABLE (runfile.rs): the kernel refuses one over 65536 bytes, and
// kernels that also check ELF_MIN_ALIGN one over the page size. 4096 is the
// stricter of the two; real programs use well under 1 KiB.
const MAX_PHDR_TABLE = 4096;

// The class, byte order and machine of the ELF program at the start of `head`
// (a file's first bytes, a Uint8Array or array) of a file of `size` bytes, or
// null when it is not a well-formed program. The same checks as workspace-core's
// elf_kind (runfile.rs):
// - the magic, class 32 or 64 bit, a byte order, version 1;
// - type ET_EXEC or ET_DYN;
// - a program header table of 1 or more entries of the right size, inside the
//   file and no larger than the kernel loads;
// - at least one PT_LOAD among the entries `head` holds.
export function elfHeader(head, size) {
    if (!head || head.length < 52 || !Number.isFinite(size)) return null;
    if (head[0] !== 0x7f || head[1] !== 0x45 || head[2] !== 0x4c || head[3] !== 0x46) return null;
    const cls = head[4];
    const data = head[5];
    if ((cls !== 1 && cls !== 2) || (data !== 1 && data !== 2) || head[6] !== 1) return null;
    const le = data === 1;
    const u16 = (i) => (i + 2 > head.length ? NaN
        : le ? head[i] | (head[i + 1] << 8) : (head[i] << 8) | head[i + 1]);
    const u32 = (i) => (i + 4 > head.length ? NaN
        : le ? (head[i] | (head[i + 1] << 8) | (head[i + 2] << 16) | (head[i + 3] << 24)) >>> 0
            : ((head[i] << 24) | (head[i + 1] << 16) | (head[i + 2] << 8) | head[i + 3]) >>> 0);
    const u64 = (i) => {
        const lo = u32(le ? i : i + 4);
        const hi = u32(le ? i + 4 : i);
        return hi > 0x1fffff ? NaN : hi * 0x100000000 + lo; // past 2^53: no real offset
    };
    const type = u16(16);
    if (type !== 2 && type !== 3) return null; // ET_EXEC, ET_DYN
    const machine = u16(18);
    const [phoff, phentsize, phnum, entry] = cls === 2
        ? [u64(32), u16(54), u16(56), 56]
        : [u32(28), u16(42), u16(44), 32];
    if (!Number.isFinite(phoff) || phentsize !== entry || !(phnum >= 1)) return null;
    const table = phnum * phentsize;
    if (table > MAX_PHDR_TABLE || phoff + table > size) return null;
    let load = false;
    for (let k = 0; k < phnum && !load; k++) load = u32(phoff + k * phentsize) === 1; // PT_LOAD
    return load ? { cls, data, machine } : null;
}

// This machine's ELF kind, from the running program (/proc/self/exe). Read
// once. Null when it can't be read; then nothing counts as runnable.
let hostElf;
export function hostElfHeader() {
    if (hostElf === undefined) {
        const head = readStart('/proc/self/exe', ELF_READ_BYTES);
        let size = NaN;
        try {
            size = Gio.File.new_for_path('/proc/self/exe')
                .query_info('standard::size', Gio.FileQueryInfoFlags.NONE, null).get_size();
        } catch (e) { /* null below */ }
        hostElf = elfHeader(head, size);
    }
    return hostElf;
}

// Whether `head` (the first bytes of a file of `size` bytes) is an ELF program
// for this machine: same class, byte order and architecture as the running
// program. Whatever passes is still started only through the Core (see
// runFileOnCore): this check keeps obvious non-programs from getting that far.
export function isElf(head, size, host = hostElfHeader()) {
    const h = elfHeader(head, size);
    return !!h && !!host && h.machine === host.machine && h.cls === host.cls && h.data === host.data;
}

// Up to `n` bytes from the start of the regular file at `path`, or null.
function readStart(path, n) {
    let stream = null;
    try {
        stream = Gio.File.new_for_path(path).read(null);
        return stream.read_bytes(n, null).toArray();
    } catch (e) {
        return null;
    } finally {
        try { stream?.close(null); } catch (e) { /* closed either way */ }
    }
}

// Up to `n` bytes from the start of `file` (a Gio.File), read without blocking
// the main loop. Resolves to a Uint8Array, or null when it can't be read. The
// caller checks the file is regular first.
export function readStartAsync(file, n, cancellable = null) {
    return new Promise((resolve) => {
        file.read_async(GLib.PRIORITY_DEFAULT, cancellable, (f, res) => {
            let stream;
            try {
                stream = f.read_finish(res);
            } catch (e) {
                resolve(null);
                return;
            }
            stream.read_bytes_async(n, GLib.PRIORITY_DEFAULT, cancellable, (st, r) => {
                let head = null;
                try {
                    head = st.read_bytes_finish(r).toArray();
                } catch (e) { /* unreadable: null */ }
                st.close_async(GLib.PRIORITY_DEFAULT, null, (c, cr) => {
                    try { c.close_finish(cr); } catch (e) { /* closed either way */ }
                });
                resolve(head);
            });
        });
    });
}

// Why the file at `path` can't run as a program, or null when it can: a
// regular file with the exec bit that is an ELF program for this machine.
// 'missing', 'not-a-program', 'not-executable', or 'other-machine' for a
// program built for another kind of computer (32-bit, ARM).
// Asynchronous, so a file on a hung mount never blocks the main loop.
export function whyNotRunnable(path, cancellable = null) {
    const file = Gio.File.new_for_path(path);
    return new Promise((resolve) => {
        file.query_info_async('standard::type,standard::size,access::can-execute',
            Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_DEFAULT, cancellable, (f, res) => {
                let info;
                try {
                    info = f.query_info_finish(res);
                } catch (e) {
                    resolve('missing');
                    return;
                }
                if (info.get_file_type() !== Gio.FileType.REGULAR) {
                    resolve('not-a-program');
                    return;
                }
                if (!info.get_attribute_boolean('access::can-execute')) {
                    resolve('not-executable');
                    return;
                }
                readStartAsync(f, ELF_READ_BYTES, cancellable).then((head) => {
                    const size = info.get_size();
                    if (isElf(head, size)) resolve(null);
                    else resolve(elfHeader(head, size) && hostElfHeader() ? 'other-machine' : 'not-a-program');
                });
            });
    });
}

// Run the file at `path` as a program, through the Core (Core1.RunFile). Every
// way to spawn it from here (setsid, systemd-run, GLib) goes through glibc's
// execvp, which runs a file the kernel refuses (ENOEXEC) with /bin/sh. The Core
// checks the file again and runs it through execv, which never does. When the
// Core can't be asked, nothing runs and the user is told. `extraEnv` may carry
// the launch's activation token (XDG_ACTIVATION_TOKEN, DESKTOP_STARTUP_ID);
// the Core drops anything else. Resolves to the started process's pid, or 0
// when nothing started (a file the Core refused, it notifies about itself).
// `origin` is the connector of the screen the launch came from (see noteLaunch).
export function runFileOnCore(path, name = GLib.path_get_basename(path), extraEnv = [], origin = launchOrigin) {
    const env = (Array.isArray(extraEnv) ? extraEnv : []).filter((e) => typeof e === 'string');
    log(`runFileOnCore: ${name} -> the Core`);
    return new Promise((resolve) => {
        try {
            Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1',
                'RunFile', new GLib.Variant('(sas)', [path, env]), null,
                Gio.DBusCallFlags.NO_AUTO_START, 10000, null, (c, r) => {
                    try {
                        const [pid] = c.call_finish(r).deepUnpack();
                        noteLaunch(pid, origin);
                        resolve(Number.isInteger(pid) && pid > 0 ? pid : 0);
                    } catch (e) {
                        log(`runFileOnCore: the Core did not take ${name}: ${e.message}`);
                        refuseLaunch(name,
                            'The shell could not start it. Programs and AppImages start through the compositor, which did not answer.');
                        resolve(0);
                    }
                });
        } catch (e) {
            refuseLaunch(name, 'The shell could not start it.');
            resolve(0);
        }
    });
}

export function isAppImageName(name) {
    return typeof name === 'string' && name.length > 9 && /\.appimage$/i.test(name);
}

// One trailing architecture, OS, release or version token of an AppImage file
// name ("-x86_64", "-linux", "-3.0.2", "_v1.4").
const NAME_SUFFIX = /[-_ .](?:x86[-_]64|amd64|aarch64|arm64|armhf|armv7l|i[3-6]86|x64|linux|stable|v?\d+(?:\.\d+)+[a-z0-9]*|v\d+)$/i;

// The name an AppImage is listed under: the file name without its extension,
// trailing architecture and version tokens, or a "(2)" download copy suffix
// ("Affinity-3.0.2-x86_64.AppImage" lists as "Affinity"). Control characters
// become spaces. The file itself is never run or opened to find a better name.
export function appImageDisplayName(fileName) {
    const full = appImageFullName(fileName);
    let n = full;
    for (let i = 0; i < 8; i++) {
        const next = n.replace(/\s*\(\d+\)$/, '').replace(NAME_SUFFIX, '');
        if (next === n) break;
        n = next;
    }
    n = n.trim();
    return n || full.trim() || String(fileName);
}

// The file name without ".AppImage", control characters as spaces. Listed in
// place of the short name when two AppImages would share one (two versions of
// Krita), so they can be told apart.
export function appImageFullName(fileName) {
    return String(fileName).replace(/\.appimage$/i, '').replace(/[\u0000-\u001f\u007f]/g, ' ').trim()
        || String(fileName);
}

// `path` with every symlink followed, in the folders above it too, and `.`/`..`
// collapsed, without opening the file. Used to tell whether two paths name the
// same AppImage. A `..` goes up from where the links before it led, as the
// kernel does (`jump/..` with `jump` a link is not where `jump` sits). At most
// 40 links are followed, so a loop ends; a dangling or unreadable link stops
// there and the rest of the path is kept as written.
export function resolveLinks(path) {
    const abs = GLib.path_is_absolute(path) ? path : GLib.build_filenamev([GLib.get_current_dir(), path]);
    let parts = abs.split('/').filter(Boolean);
    let cur = '/';
    let hops = 0;
    while (parts.length) {
        const part = parts.shift();
        if (part === '.') continue;
        if (part === '..') {
            cur = GLib.path_get_dirname(cur);
            continue;
        }
        const next = cur === '/' ? `/${part}` : `${cur}/${part}`;
        let target = null;
        if (hops < 40) {
            try {
                const info = Gio.File.new_for_path(next).query_info(
                    'standard::is-symlink,standard::symlink-target',
                    Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
                if (info.get_is_symlink()) target = info.get_symlink_target();
            } catch (e) {
                // Missing or unreadable: keep the name as it is.
            }
        }
        if (target) {
            hops += 1;
            parts = target.split('/').filter(Boolean).concat(parts);
            if (GLib.path_is_absolute(target)) cur = '/';
            continue;
        }
        cur = next;
    }
    return cur;
}

// The program an Exec line's words start: the first word, after `env` and its
// NAME=value words, and after `appimage-run` (NixOS). A later argument is a file
// the program opens, not a program. The same rule as workspace-core's exec_target.
function execTarget(argv) {
    let i = 0;
    if (GLib.path_get_basename(argv[i] ?? '') === 'env') {
        i += 1;
        while (i < argv.length && argv[i].includes('=') && !argv[i].startsWith('/')) i += 1;
    }
    if (GLib.path_get_basename(argv[i] ?? '') === 'appimage-run') i += 1;
    return argv[i];
}

// The AppImages a desktop entry starts: an absolute `*.AppImage` path as the
// program of its Exec (execTarget), or its TryExec (AppImageLauncher and Gear
// Lever write such entries). Those files are already listed through the entry
// and must not show up a second time.
export function appImageTargetsOf(info) {
    const out = [];
    const add = (arg) => {
        if (typeof arg === 'string' && GLib.path_is_absolute(arg)
            && isAppImageName(GLib.path_get_basename(arg))) out.push(arg);
    };
    const cmd = info.get_commandline?.();
    if (cmd && /appimage/i.test(cmd)) {
        try {
            add(execTarget(parseExec(cmd, {}).argv));
        } catch (e) {
            // An Exec we can't split launches nothing either; nothing to hide.
        }
    }
    try {
        add(info.get_string?.('TryExec'));
    } catch (e) { /* no TryExec */ }
    return out;
}

// Whether `path` is a regular file we may execute. Asked again at launch, not
// trusted from the scan: the bit may have changed since.
export function canExecute(path) {
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'standard::type,access::can-execute', Gio.FileQueryInfoFlags.NONE, null);
        return info.get_file_type() === Gio.FileType.REGULAR
            && info.get_attribute_boolean('access::can-execute');
    } catch (e) {
        return false;
    }
}

// A desktop notification from the shell, fire and forget. Used when a click
// cannot do what it was asked to, so it does not fail silently.
function notifyUser(summary, body) {
    try {
        Gio.DBus.session.call(
            'org.freedesktop.Notifications', '/org/freedesktop/Notifications',
            'org.freedesktop.Notifications', 'Notify',
            new GLib.Variant('(susssasa{sv}i)', ['Workspace', 0, 'dialog-warning', summary, body, [], {}, 6000]),
            null, Gio.DBusCallFlags.NONE, -1, null, (c, r) => {
                try { c.call_finish(r); } catch (e) { /* no notification daemon */ }
            });
    } catch (e) { /* no session bus: the log line stands */ }
}

// Start the AppImage at `path`. It must already be executable: this never sets
// the exec bit for the user. It must also be an ELF program for this machine
// (see isElf). It runs through the Core (runFileOnCore), never through a
// spawn here. When a check fails, the user gets a notification that says so.
// The checks are asynchronous, so a file on a hung mount never freezes the
// caller. Resolves to the started process's pid, or 0 when nothing started.
export async function launchAppImage(path, name = GLib.path_get_basename(path), extraEnv = []) {
    // Read before the first await: launchingFrom() has reset it by the time
    // the check below finishes.
    const origin = launchOrigin;
    const why = await whyNotRunnable(path);
    if (why === 'not-executable') {
        refuseLaunch(name,
            'The AppImage is not marked as executable. In Files, open its Properties and allow it to run as a program.');
        return 0;
    }
    if (why) {
        refuseLaunch(name, {
            'missing': 'The file was moved or deleted.',
            'other-machine': 'It is built for another kind of computer.',
        }[why] || 'The file is not an AppImage program.');
        return 0;
    }
    return runFileOnCore(path, name, extraEnv, origin);
}

// The AppImages in `dirs` (top level only), as { path, name, mtime }. Skips
// anything that is not a regular file once symlinks are followed, files named in
// `skip` (resolved paths, see resolveLinks), and a file reached twice through
// links. Reads at most `maxEntries` entries per folder and returns at most `max`
// AppImages. A missing or unreadable folder is skipped. Nothing here opens or
// runs an AppImage.
export function scanAppImageDirs(dirs, {
    skip = new Set(), maxEntries = APPIMAGE_SCAN_MAX_ENTRIES, max = APPIMAGE_MAX,
} = {}) {
    const out = [];
    const seen = new Set(skip);
    for (const dir of dirs) {
        if (out.length >= max) break;
        let en = null;
        try {
            // Not following links here: an entry that is not an AppImage then
            // costs no stat of whatever its link points at.
            en = Gio.File.new_for_path(dir).enumerate_children(
                'standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            let read = 0;
            let fi;
            while (out.length < max && read < maxEntries && (fi = en.next_file(null)) !== null) {
                read += 1;
                try {
                    const fileName = fi.get_name();
                    if (!isAppImageName(fileName)) continue;
                    const path = GLib.build_filenamev([dir, fileName]);
                    // Followed through symlinks: a FIFO, socket, device or folder
                    // named *.AppImage is not one, and a dangling link is nothing.
                    const target = Gio.File.new_for_path(path).query_info(
                        'standard::type,time::modified', Gio.FileQueryInfoFlags.NONE, null);
                    if (target.get_file_type() !== Gio.FileType.REGULAR) continue;
                    const real = resolveLinks(path);
                    if (seen.has(real) || seen.has(path)) continue;
                    seen.add(real);
                    out.push({
                        path,
                        fileName,
                        name: appImageDisplayName(fileName),
                        mtime: target.get_attribute_uint64('time::modified') || 0,
                    });
                } catch (e) {
                    // One odd entry (a name GLib can't convert) skips that entry.
                }
            }
        } catch (e) {
            // Missing or unreadable folder: no AppImages from it.
        } finally {
            if (en) {
                try { en.close(null); } catch (e) { /* already closed */ }
            }
        }
    }
    return out;
}

// The search fields (app-search.js) of a desktop app: its localised and plain
// Name, GenericName, Keywords and Comment, the program it runs, its Categories
// and its desktop id. One broken entry gives just its name.
export function searchFieldsOfInfo(info) {
    const str = (key) => {
        try {
            return typeof info.get_string === 'function' ? info.get_string(key) : null;
        } catch (e) {
            return null;
        }
    };
    const call = (fn) => {
        try {
            return typeof info[fn] === 'function' ? info[fn]() : null;
        } catch (e) {
            return null;
        }
    };
    const split = (v) => (typeof v === 'string' ? v.split(';') : []);
    const keywords = call('get_keywords');
    return searchFields({
        name: [call('get_name'), str('Name')],
        id: call('get_id'),
        generic: [call('get_generic_name'), str('GenericName')],
        keywords: [...(Array.isArray(keywords) ? keywords : []), ...split(str('Keywords'))],
        exec: str('Exec') ?? call('get_commandline'),
        categories: split(call('get_categories')),
        comment: [call('get_description'), str('Comment')],
    });
}

// All XDG-visible apps + AppImages. Sorted A→Z by default (the launcher's list
// behaviour); the grid re-sorts per its mode.
export function discoverApps() {
    const apps = [];
    // AppImages a desktop entry already starts, by resolved path.
    const integrated = new Set();

    for (const info of Gio.AppInfo.get_all()) {
        if (!info.should_show()) continue; // honours NoDisplay / Hidden / OnlyShowIn
        const cmd = info.get_commandline();
        const desktopPath = typeof info.get_filename === 'function' ? info.get_filename() : null;
        const images = appImageTargetsOf(info).map(resolveLinks);
        for (const target of images) integrated.add(target);
        let fields = null;
        apps.push({
            id: `desktop:${info.get_id()}`,
            name: info.get_name() || info.get_id(),
            kind: classify(cmd),
            icon: desktopAppIcon(info),
            mtime: mtimeOf(desktopPath),
            info,
            images,
            // Built on the first search, not on every discovery (about 5 ms for
            // 200 apps).
            get search() {
                fields ??= searchFieldsOfInfo(info);
                return fields;
            },
            launch: (extraEnv = [], ctx = null) => spawnOnCore(info, [], [], extraEnv, ctx),
        });
    }

    scanAppImages(apps, { skip: integrated });
    return dedupeApps(apps).sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
}

// De-dupe desktop entries by name+kind (a native and a Flatpak build of the same
// app both stay). An AppImage found in a folder is its own file: the scan already
// dropped second paths to it, so it is never dropped for its name.
export function dedupeApps(apps) {
    const seen = new Set();
    return apps.filter((a) => {
        if (a.kind === 'appimage' && a.path) return true;
        // Two entries that start different AppImage files (two versions of
        // Krita, each integrated) are two apps.
        const key = `${a.name}\0${a.kind}\0${(a.images || []).join('\0')}`;
        return seen.has(key) ? false : (seen.add(key), true);
    });
}

// Append the AppImages from appImageDirs() to `apps`, minus the resolved paths in
// `skip`. Each gets a generic AppImage icon: the real one lives inside the image,
// and reading it would mean mounting or running the file.
export function scanAppImages(apps, { skip = new Set(), dirs = appImageDirs() } = {}) {
    const found = scanAppImageDirs(dirs, { skip });
    // A short name two AppImages would share (with each other or an AppImage's
    // desktop entry) gives way to the full file name, for the found ones only.
    const count = new Map();
    for (const n of [...apps.filter((a) => a.kind === 'appimage').map((a) => a.name), ...found.map((f) => f.name)]) {
        count.set(n, (count.get(n) || 0) + 1);
    }
    for (const f of found) {
        const { path, mtime } = f;
        const name = count.get(f.name) > 1 ? appImageFullName(f.fileName) : f.name;
        apps.push({
            id: `appimage:${path}`,
            name,
            kind: 'appimage',
            icon: Gio.ThemedIcon.new_from_names(['application-vnd.appimage', 'application-x-executable']),
            mtime,
            path,
            // The file name finds it too, as in the overview.
            search: searchFields({ name, alias: f.fileName.replace(/\.appimage$/i, '') }),
            launch: (extraEnv = []) => launchAppImage(path, name, extraEnv),
        });
    }
}
