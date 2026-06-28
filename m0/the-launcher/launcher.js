#!/usr/bin/env -S gjs -m
//
// the-launcher — a minimal app launcher for the shell.
//
// Lists every installed application: native .desktop apps, Flatpak and Snap (all of
// which export .desktop into XDG_DATA_DIRS, so Gio.AppInfo sees them) PLUS AppImages
// dropped in ~/Applications (which have no .desktop, so we scan for them). Shows a
// text list you can filter by typing, navigate with Up/Down, and launch with Enter
// or a click. Escape closes it.
//
// Run inside the Core's session (overlay layer-shell surface):
//   WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland GSK_RENDERER=gl \
//     LD_PRELOAD=/usr/lib/libgtk4-layer-shell.so.0 gjs -m launcher.js
//
// Headless check (no window — prints the discovered apps and exits):
//   gjs -m launcher.js --list
//
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';

// ---- Discovery -------------------------------------------------------------

// Classify by how the .desktop's command launches it (for the list label only).
function classify(commandline) {
    if (!commandline) return 'app';
    if (commandline.includes('flatpak run')) return 'flatpak';
    if (commandline.includes('snap run') || commandline.includes('/snap/')) return 'snap';
    return 'native';
}

// Launch a .desktop app by spawning its Exec line DIRECTLY, inheriting this
// process's environment (hence the Core's WAYLAND_DISPLAY). We deliberately avoid
// Gio.AppInfo.launch(): for DBus-activatable apps it hands the launch to the host
// session bus / systemd, which starts them with the HOST's WAYLAND_DISPLAY — so
// they'd open on the host compositor instead of inside the Core. Throws on a bad
// Exec line or a spawn failure, so the caller keeps the UI open and logs it.
// Apps we spawn must NOT inherit our LD_PRELOAD=libgtk4-layer-shell: it drags GTK4
// into a GTK2/3 app (e.g. gedit) and crashes it ("GTK 2/3 and GTK 4 in the same
// process is not supported"). Hand each launched child a copy of our environment with
// only the layer-shell shim stripped from LD_PRELOAD — any UNRELATED preloads the user
// set are kept, and everything else (WAYLAND_DISPLAY, GDK_BACKEND, …) is untouched.
function childEnv() {
    return GLib.get_environ()
        .map((e) => {
            if (!e.startsWith('LD_PRELOAD=')) return e;
            // LD_PRELOAD entries are space- or colon-separated.
            const kept = e
                .slice('LD_PRELOAD='.length)
                .split(/[\s:]+/)
                .filter((p) => p && !p.includes('libgtk4-layer-shell'));
            return kept.length ? `LD_PRELOAD=${kept.join(':')}` : null;
        })
        .filter((e) => e !== null);
}

// Reap a spawned child (DO_NOT_REAP_CHILD) so it can't linger as a zombie in this
// long-lived process.
function reap(pid) {
    GLib.child_watch_add(GLib.PRIORITY_DEFAULT, pid, (p) => GLib.spawn_close_pid(p));
}

function spawnOnCore(info) {
    const cmd = info.get_commandline();
    // Some .desktop files (DBusActivatable=true) legitimately omit Exec. We can't
    // spawn those directly, so fall back to Gio.AppInfo.launch() — they may open on
    // the host session (DBus activation), but launching beats refusing to launch.
    if (!cmd) {
        if (!info.launch([], null)) throw new Error(`launch failed for ${info.get_id()}`);
        return;
    }
    // Handle Exec field codes per the Desktop Entry spec. The file/URL ones
    // (%f %F %u %U %d %D %n %N %v %m) we strip — we launch with no files. But
    // %i %c %k must be EXPANDED, not dropped: %i → `--icon <icon>` (two args),
    // %c → the app's display name, %k → the .desktop path. Shell-quote each value
    // so shell_parse_argv re-splits them into the right argv. %% is a literal %.
    const icon = info.get_icon();
    const iconName =
        icon instanceof Gio.ThemedIcon ? icon.get_names()[0]
        : icon instanceof Gio.FileIcon ? icon.get_file().get_path()
        : null;
    // Feature-detect get_filename (DesktopAppInfo) rather than referencing
    // Gio.DesktopAppInfo, which is deprecated (moved to the GioUnix library).
    const desktopPath = typeof info.get_filename === 'function' ? info.get_filename() : null;
    const name = info.get_name();
    const stripped = cmd
        .replace(/%%/g, '\x00')
        .replace(/%i/g, iconName ? `--icon ${GLib.shell_quote(iconName)}` : '')
        .replace(/%c/g, name ? GLib.shell_quote(name) : '')
        .replace(/%k/g, desktopPath ? GLib.shell_quote(desktopPath) : '')
        .replace(/%[fFuUdDnNvm]/g, '')
        .replace(/\x00/g, '%')
        .trim();
    const [ok, argv] = GLib.shell_parse_argv(stripped);
    if (!ok || argv.length === 0) throw new Error(`unparseable Exec: ${cmd}`);
    // childEnv() = our env minus LD_PRELOAD (the Core's WAYLAND_DISPLAY stays, so the
    // app reaches the Core); SEARCH_PATH resolves bare program names. spawn_async throws
    // if the program can't be started.
    GLib.spawn_async(null, argv, childEnv(), GLib.SpawnFlags.SEARCH_PATH, null);
}

// All XDG-visible apps (native + Flatpak + Snap), filtered to the ones meant to be
// shown, then AppImages in ~/Applications. Returns [{ name, kind, launch() }].
function discoverApps() {
    const apps = [];

    for (const info of Gio.AppInfo.get_all()) {
        if (!info.should_show()) continue; // honours NoDisplay / Hidden / OnlyShowIn
        const cmd = info.get_commandline();
        apps.push({
            name: info.get_name() || info.get_id(),
            kind: classify(cmd),
            launch: () => spawnOnCore(info),
        });
    }

    // The AppImage scan reads ~/Applications, which can fail (not a dir, unreadable,
    // I/O error). Degrade gracefully: log + keep the XDG apps already collected, never
    // throw — discoverApps runs at module top level (--list) and inside the SIGUSR1
    // toggle, where a throw would abort the process.
    try {
        scanAppImages(apps);
    } catch (e) {
        logError(e, 'the-launcher: AppImage scan failed; listing XDG apps only');
    }

    // De-dupe by name+kind (so a native and a Flatpak build of the same app both
    // stay — only true duplicates are dropped) and sort case-insensitively.
    const seen = new Set();
    return apps
        .filter((a) => {
            const key = `${a.name}\0${a.kind}`;
            return seen.has(key) ? false : (seen.add(key), true);
        })
        .sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
}

// Append AppImages found in ~/Applications to `apps`. Throws on an unreadable dir;
// the caller treats that as "no AppImages".
function scanAppImages(apps) {
    const home = GLib.get_home_dir();
    const appsDir = Gio.File.new_for_path(`${home}/Applications`);
    if (!appsDir.query_exists(null)) return;
    const en = appsDir.enumerate_children(
        'standard::name,standard::type',
        Gio.FileQueryInfoFlags.NONE,
        null,
    );
    try {
        let fi;
        while ((fi = en.next_file(null)) !== null) {
            if (fi.get_file_type() === Gio.FileType.DIRECTORY) continue;
            const name = fi.get_name();
            // Only actual AppImages — not every executable in the folder (scripts,
            // binaries) which would be mislabelled and clutter the list.
            if (!name.toLowerCase().endsWith('.appimage')) continue;
            const path = `${home}/Applications/${name}`;
            apps.push({
                name: name.replace(/\.AppImage$/i, ''),
                kind: 'appimage',
                launch: () => {
                    // chmod SYNCHRONOUSLY and check its exit status, so a failure
                    // (missing/permission) throws here and the caller keeps the UI
                    // open instead of closing on a no-op. Then spawn the AppImage
                    // (spawn_async throws if the binary itself can't be started).
                    const [, , , status] = GLib.spawn_sync(
                        null,
                        ['chmod', '+x', path],
                        childEnv(),
                        GLib.SpawnFlags.SEARCH_PATH,
                        null,
                    );
                    GLib.spawn_check_exit_status(status);
                    const [, pid] = GLib.spawn_async(
                        null,
                        [path],
                        childEnv(),
                        GLib.SpawnFlags.DO_NOT_REAP_CHILD,
                        null,
                    );
                    reap(pid); // don't leak a zombie in the resident launcher
                    return true;
                },
            });
        }
    } finally {
        try {
            en.close(null); // don't leak the dir fd
        } catch (e) {
            logError(e, 'the-launcher: closing AppImage dir enumerator failed');
        }
    }
}

// ---- Headless mode ---------------------------------------------------------

if (ARGV.includes('--list')) {
    const apps = discoverApps();
    for (const a of apps) print(`${a.kind.padEnd(8)} ${a.name}`);
    print(`\n${apps.length} apps`);
    system.exit(0);
}

// Lazy-load gtk4-layer-shell only for the UI path (NOT --list), so the headless
// listing works on systems without the layer-shell typelib. null => plain window.
const LayerShell = await import('gi://Gtk4LayerShell')
    .then((m) => m.default)
    .catch(() => null);

// `GLib.unix_signal_add` is deprecated (moved to the GLibUnix platform library).
// Lazy-import it here (after the --list early-exit) so headless mode doesn't need it;
// fall back to the (deprecated but working) GLib function if the typelib is absent.
const GLibUnix = await import('gi://GLibUnix')
    .then((m) => m.default)
    .catch(() => ({ signal_add: (...args) => GLib.unix_signal_add(...args) }));

// ---- UI --------------------------------------------------------------------

const app = new Gtk.Application({
    application_id: 'org.theshell.Launcher',
    flags: Gio.ApplicationFlags.NON_UNIQUE,
});

app.connect('activate', () => {
    // Resident launcher: build the window once, keep the process alive (app.hold),
    // and SHOW/HIDE it on demand. The Core pre-warms one launcher at startup and
    // toggles it with SIGUSR1, so Super+Space is instant — the gjs/GTK/app-discovery
    // cost is paid once, here.
    app.hold();

    let apps = null; // discovered below (lazily on first show as a fallback)
    let win = null; // built once on first show, then reused
    let search = null;
    let list = null;
    let rows = [];

    const isVisible = () => win !== null && win.get_visible();

    const hideLauncher = () => {
        // Hide, do NOT destroy: destroying the resident process's only layer-shell
        // window tears down the GDK display connection ("Lost connection to Wayland
        // compositor") and the process exits. set_visible(false) keeps it resident.
        if (win) win.set_visible(false);
    };

    const buildWindow = () => {
        win = new Gtk.ApplicationWindow({ application: app, title: 'Applications' });

        // Layer-shell: an overlay surface, centred, that takes keyboard focus so
        // Up/Down/Enter/typing work. If the compositor has no wlr-layer-shell (e.g.
        // run directly on the host for testing), is_supported() is false and we just
        // show a normal window.
        if (LayerShell && LayerShell.is_supported()) {
            LayerShell.init_for_window(win);
            LayerShell.set_namespace(win, 'theshell-launcher');
            LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
            LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.EXCLUSIVE);
        }

        win.set_default_size(480, 560);

        const root = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            margin_top: 12,
            margin_bottom: 12,
            margin_start: 12,
            margin_end: 12,
            spacing: 8,
        });

        search = new Gtk.SearchEntry({ placeholder_text: 'Type to filter…' });
        root.append(search);

        list = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE });
        const scroller = new Gtk.ScrolledWindow({ vexpand: true });
        scroller.set_child(list);
        root.append(scroller);

        // One row per app; stash the app object on the row for activation.
        rows = [];
        for (const a of apps) {
            const row = new Gtk.ListBoxRow();
            row._app = a;
            const label = new Gtk.Label({
                // Escape the app name: it comes from .desktop/filenames and can contain
                // <, >, & which would otherwise be parsed as (broken) Pango markup.
                // `kind` is one of our fixed tags, so it's safe.
                label: `${GLib.markup_escape_text(a.name, -1)}    <span alpha="55%">${a.kind}</span>`,
                use_markup: true,
                xalign: 0,
                margin_top: 6,
                margin_bottom: 6,
                margin_start: 8,
                margin_end: 8,
            });
            row.set_child(label);
            list.append(row);
            rows.push(row);
        }

        const launch = (row) => {
            if (!row || !row._app) return;
            try {
                row._app.launch();
                hideLauncher(); // hide once something started; the process stays resident
            } catch (e) {
                logError(e, `the-launcher: failed to launch ${row._app.name}`);
                // Stay open so the user can pick another app.
            }
        };

        list.connect('row-activated', (_l, row) => launch(row));

        // Type-to-filter: capture keystrokes into the search entry from anywhere in
        // the window, filter the list, and keep a visible row selected so Enter works.
        const term = () => search.get_text().toLowerCase();
        list.set_filter_func((row) => row._app.name.toLowerCase().includes(term()));
        search.set_key_capture_widget(win);
        const selectFirstVisible = () => {
            const first = rows.find((r) => r.get_mapped() && r.get_child_visible() !== false && r.is_visible());
            // Fallback: first row whose filter passes.
            const r = first || rows.find((row) => row._app.name.toLowerCase().includes(term()));
            if (r) list.select_row(r);
        };
        search.connect('search-changed', () => {
            list.invalidate_filter();
            selectFirstVisible();
        });
        // Enter in the search entry launches the current selection.
        search.connect('activate', () => launch(list.get_selected_row()));

        // Escape hides the launcher. Use the CAPTURE phase so this runs BEFORE the
        // GtkSearchEntry's built-in Escape handling, which otherwise eats Escape to
        // clear the search (so Escape did nothing until focus left the entry).
        const keys = new Gtk.EventControllerKey();
        keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
        keys.connect('key-pressed', (_c, keyval) => {
            if (keyval === Gdk.KEY_Escape) {
                hideLauncher();
                return true;
            }
            return false;
        });
        win.add_controller(keys);

        // A compositor/WM close just hides (keep the window for reuse). Returning true
        // stops the default destroy, so the resident window survives for next time.
        win.connect('close-request', () => {
            hideLauncher();
            return true;
        });

        win.set_child(root);
    };

    const showLauncher = () => {
        if (!apps) apps = discoverApps(); // fallback if a toggle beats the pre-warm
        if (!win) buildWindow();
        // Fresh filter + first row each show.
        search.set_text('');
        list.invalidate_filter();
        if (rows.length) list.select_row(rows[0]);
        win.set_visible(true);
        win.present();
        search.grab_focus();
    };

    // Install the SIGUSR1 handler BEFORE the slow discoverApps() below: the default
    // disposition for SIGUSR1 is "terminate", so a Super+Space that arrives before
    // the handler is installed would kill this pre-warmed process. GJS doesn't expose
    // signal-number constants; 10 = SIGUSR1 on Linux. GLibUnix.signal_add replaces the
    // deprecated GLib.unix_signal_add.
    GLibUnix.signal_add(GLib.PRIORITY_DEFAULT, 10, () => {
        // GUARD: if this callback throws, GJS removes the GSource, which drops the last
        // ref on the SIGUSR1 handler and resets it to SIG_DFL (= terminate) — so the
        // next Super+Space would KILL this process. Swallow any throw and always keep
        // the source alive.
        try {
            if (isVisible()) hideLauncher();
            else showLauncher();
        } catch (e) {
            logError(e, 'the-launcher: toggle failed');
        }
        return GLib.SOURCE_CONTINUE;
    });

    // Pre-warm the app list now so the first show is instant.
    apps = discoverApps();

    // Start hidden when pre-warmed by the Core; otherwise show immediately.
    if (!ARGV.includes('--start-hidden')) showLauncher();
});

// Run with only the program name — our flags (`--list`, `--start-hidden`) are read
// from ARGV directly, so don't forward them to GApplication (it would try to parse
// `--start-hidden` as an option and could suppress `activate`). `programInvocationName`
// is not an ESM global; it lives on the already-imported `system` module.
app.run([system.programInvocationName]);
