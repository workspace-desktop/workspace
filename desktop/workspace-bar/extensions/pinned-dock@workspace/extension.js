import { barPopover, positionAway } from '../../popover.js';

// Pinned dock — pinned APPS and FILES as square icons, Ubuntu-dock style.
//
//  - an app pin (`{ kind: 'app', app: '<app_id>' }`) launches its .desktop entry
//  - a file pin (`{ kind: 'file', path }`) is any file or folder. An ELF program or
//    AppImage, or a shell script, with the exec bit set runs; anything else opens with
//    its default app (folders in the file manager). An AppImage without the exec bit is
//    never made executable here: the click says so instead. See fileAction in pins.js.
//  - everything launches INSIDE the shell: the bar's WAYLAND_DISPLAY points at the
//    Core's socket and children inherit it
//
// Pins live in `<dataDir>/pins.json` — deliberately this extension's ctx.dataDir, so
// the taskbar's "Pin <app>" (which appends to the same file by uuid) needs no other
// channel; a file monitor makes external writes (taskbar, hand edits) apply live.
// Right-click a pin to unpin it; right-click the dock's padding to pin a file or a
// folder via a chooser. Files and folders dragged from the file manager onto the dock
// are pinned too.

import {
    dockIconSide,
    dockItemAt,
    installDockCss,
    TASKBAR_UUID,
    makeIndicator,
    normalizeIndicators,
    pickedIndicators,
    sizeDockButton,
} from '../../indicators.js';
import { desktopAppInfo, onAppsChanged, pinAppInfo, pinAppKey, pinIcon, windowKeys } from '../../appinfo.js';
import { indicatorKey, makeRefresher, runningByApp as runningOf, sameRunning } from '../../winlist.js';
import { touchedNames } from '../../filewatch.js';
import { readThumbnail } from '../../thumbs.js';
import { attachMagnify, dockIconSize, installMagnifyCss, magnifyFit, setMagnifyEdge } from '../../magnify.js';
import {
    MAX_DROP, addPins, fileAction, isElf, isPinned, needsHead, pinForPath, pinIdentity, readHead, removePin,
    refuseLaunch, runFileOnCore,
    readPins as readPinsFile, writePins as writePinsFile,
} from '../../pins.js';

export function enable(ctx) {
    const { Gtk, Gdk, Gio, GLib } = ctx;

    installDockCss({ Gtk, Gdk });

    const box = new Gtk.Box({ spacing: 2 });
    // `magnify: true` (per placement): the hovered icon grows, see magnify.js.
    const magnify = ctx.settings?.magnify === true;
    if (magnify) installMagnifyCss({ Gtk, Gdk });
    let pins = [];
    let rendered = []; // pins in on-screen order (reverse flips it) — hit tests index this

    const pinsPath = GLib.build_filenamev([ctx.dataDir, 'pins.json']);
    const settingsPath = GLib.build_filenamev([ctx.dataDir, 'settings.json']);

    // Dock-wide layout settings. `reverse` flips flow along the bar's axis: bottom-up
    // on a vertical bar, right-to-left on a horizontal one. NOTE: dataDir is per
    // extension, not per bar — two pinned docks on different bars share the flag.
    let settings = { reverse: false };
    const readSettings = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(settingsPath);
            const parsed = ok ? JSON.parse(new TextDecoder().decode(bytes)) : null;
            settings = { reverse: parsed?.reverse === true };
        } catch (e) {
            // missing/corrupt -> defaults, never a crash
            settings = { reverse: false };
        }
    };
    const writeSettings = () => {
        try {
            GLib.file_set_contents(settingsPath, `${JSON.stringify(settings, null, 2)}\n`);
        } catch (e) {
            ctx.logError(e, 'pinned-dock: could not write settings.json');
        }
    };
    readSettings();

    // The marks of the running apps: the bar's own setting, and beside a taskbar
    // what the user picked in its menu. Never from this dock's settings.json.
    // Older versions saved a copy there that no menu could change.
    const placedMarks = normalizeIndicators(ctx.settings?.indicators);
    const taskbarDir = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'bar', TASKBAR_UUID]);
    const taskbarSettings = GLib.build_filenamev([taskbarDir, 'settings.json']);
    let pickedMarks = pickedIndicators(GLib, taskbarSettings);
    const marks = () => (ctx.extensionEnabled?.(TASKBAR_UUID) ? { ...placedMarks, ...pickedMarks } : placedMarks);

    const vertical = () => ctx.barEdge === 'left' || ctx.barEdge === 'right';

    const iconSide = () => dockIconSide(ctx);

    // Missing, corrupt or hostile file: the valid pins only, or an empty dock.
    const readPins = () => readPinsFile(pinsPath);
    const writePins = () => {
        if (writePinsFile(pinsPath, pins)) return true;
        ctx.log('pinned-dock: could not write pins.json');
        return false;
    };

    const nameOf = (p) => {
        if (p.kind === 'app') {
            const info = pinAppInfo(p);
            return (info && info.get_display_name()) || p.app;
        }
        // Display form: a name that is not valid UTF-8 or holds a newline still
        // shows as one readable line.
        return GLib.filename_display_basename(p.path).replace(/[\u0000-\u001f\u007f]/g, ' ');
    };
    const tooltipOf = (p) => {
        if (p.kind === 'app') return nameOf(p);
        const dir = GLib.filename_display_name(GLib.path_get_dirname(p.path)).replace(/[\u0000-\u001f\u007f]/g, ' ');
        return `${nameOf(p)}\n${dir}`;
    };

    // File pin icons: the file's own icon (a folder's, a mime type's), or its
    // thumbnail when the file manager already made one. Asked asynchronously and
    // cached per path, so a pin on a slow or hung network mount never blocks a
    // render. Until the answer comes, a generic icon shows.
    const fileIcons = new Map(); // path -> Gio.Icon
    // The last action labels the menu and identifies a missing program.
    // A click always checks the file again before running it.
    const fileActions = new Map();
    // path -> { apply }, the query that runs and the latest render's callback. One
    // per path: a render replaces the widget, so an older callback would only paint
    // a widget that is gone, and a list of them grew with every render while a
    // query hung on a slow mount. Unpinning drops it, and its answer with it.
    const iconWaiters = new Map();
    const iconCancel = new Gio.Cancellable();
    ctx.onCleanup(() => iconCancel.cancel());
    // Forget icons of paths that are no longer pinned, so a path unpinned and
    // pinned again is asked afresh (it may be a different file by then).
    const pruneFileIcons = () => {
        const keep = new Set(pins.filter((p) => p.kind === 'file').map((p) => p.path));
        for (const path of [...fileIcons.keys()]) if (!keep.has(path)) fileIcons.delete(path);
        for (const path of [...fileActions.keys()]) if (!keep.has(path)) fileActions.delete(path);
        for (const path of [...iconWaiters.keys()]) if (!keep.has(path)) iconWaiters.delete(path);
    };
    const isFilePin = (path) => pins.some((p) => p.kind === 'file' && p.path === path);
    const fileFacts = (info, path) => ({
        fileType: info.get_file_type(),
        contentType: info.get_content_type(),
        canExecute: info.get_attribute_boolean('access::can-execute'),
        name: GLib.path_get_basename(path),
        size: info.get_size(),
    });
    const genericFileIcon = (p) => Gio.ThemedIcon.new_from_names(
        /\.appimage$/i.test(p.path) ? ['application-vnd.appimage', 'application-x-executable'] : ['text-x-generic']);
    const fileIcon = (p, apply) => {
        const cached = fileIcons.get(p.path);
        if (cached) {
            apply(cached);
            return;
        }
        apply(genericFileIcon(p));
        const asked = iconWaiters.get(p.path);
        if (asked) {
            asked.apply = apply;
            return;
        }
        const waiter = { apply };
        iconWaiters.set(p.path, waiter);
        Gio.File.new_for_path(p.path).query_info_async(
            'standard::icon,thumbnail::*,standard::type,standard::content-type,standard::size,access::can-execute',
            Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_LOW, iconCancel, (f, res) => {
                // Not once the pin is gone, also when its path was pinned again.
                const pinned = () => iconWaiters.get(p.path) === waiter;
                const show = (icon) => {
                    if (disposed || !pinned()) return;
                    iconWaiters.delete(p.path);
                    fileIcons.set(p.path, icon);
                    waiter.apply(icon);
                };
                if (disposed) return;
                let icon = genericFileIcon(p);
                if (!pinned()) return;
                let thumb = null;
                try {
                    const info = f.query_info_finish(res);
                    const facts = fileFacts(info, p.path);
                    if (needsHead(facts)) {
                        readHead(f, iconCancel, (head) => {
                            if (!disposed && isFilePin(p.path)) fileActions.set(p.path, fileAction({ ...facts, head }));
                        });
                    } else {
                        fileActions.set(p.path, fileAction(facts));
                    }
                    const kind = ['large', 'xlarge', 'normal'].find(
                        (k) => info.get_attribute_boolean(`thumbnail::is-valid-${k}`));
                    if (kind) thumb = info.get_attribute_byte_string(`thumbnail::path-${kind}`);
                    icon = info.get_icon() || icon;
                } catch (e) {
                    // Gone or unreadable: the generic icon stays.
                }
                if (thumb) readThumbnail(Gio.File.new_for_path(thumb), iconCancel, (texture) => show(texture ?? icon));
                else show(icon);
            });
    };
    const iconOf = (p) => (p.kind === 'app' ? pinIcon(p) : genericFileIcon(p));

    // --- launch feedback -----------------------------------------------------
    // Starting an app can take seconds with no cursor or progress anywhere (user
    // report). The icon dims and shows a spinner until its window appears, or
    // until the attempt times out.
    const LAUNCH_TIMEOUT_MS = 20000;
    // A file pin's window has an app id the dock can't know ahead (an AppImage's
    // is its own), so its spinner goes when any new window appears, or sooner.
    const FILE_LAUNCH_TIMEOUT_MS = 8000;
    const launching = new Map(); // pin key -> timer id
    const pinKey = (p) => (p.kind === 'app' ? `app:${pinAppKey(p)}` : `file:${p.path}`);
    const markLaunching = (p) => {
        const key = pinKey(p);
        if (launching.has(key)) return;
        const ms = p.kind === 'app' ? LAUNCH_TIMEOUT_MS : FILE_LAUNCH_TIMEOUT_MS;
        const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            launching.delete(key);
            render();
            return GLib.SOURCE_REMOVE;
        });
        launching.set(key, id);
        render();
    };
    const opened = (key, running) => key.startsWith('app:') && running.has(key.slice(4));
    const clearLaunching = (key) => {
        const id = launching.get(key);
        if (id) GLib.source_remove(id);
        launching.delete(key);
    };
    // Every pending "still launching" timer goes when the extension does. These are raw
    // GLib timers, so nothing else stops them: a dock unloaded or hot-reloaded while an
    // app was still starting left a callback that fired later and called render() on a
    // widget tree that no longer existed. The hover timers next to it are already
    // handled this way; these were not.
    if (ctx.onCleanup) {
        ctx.onCleanup(() => {
            for (const id of launching.values()) {
                if (id) GLib.source_remove(id);
            }
            launching.clear();
        });
    }

    const notify = (summary, body) => {
        try {
            Gio.DBus.session.call(
                'org.freedesktop.Notifications', '/org/freedesktop/Notifications',
                'org.freedesktop.Notifications', 'Notify',
                new GLib.Variant('(susssasa{sv}i)', [
                    'Workspace', 0, 'dialog-warning', summary, body, [], {}, 5000,
                ]),
                null, Gio.DBusCallFlags.NONE, -1, null, (c, r) => {
                    try { c.call_finish(r); } catch (e) { /* no daemon: the log stands */ }
                });
        } catch (e) { /* never let feedback break a launch */ }
    };

    // A file pin's click: look at the file as it is NOW (asynchronously, so a hung
    // mount costs nothing), read its first bytes when it could run, then run, open
    // or explain. See fileAction in pins.js.
    const launchFile = (p) => {
        const file = Gio.File.new_for_path(p.path);
        file.query_info_async('standard::type,standard::content-type,standard::size,access::can-execute',
            Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_DEFAULT, iconCancel, (f, res) => {
                if (disposed) return;
                let info;
                try {
                    info = f.query_info_finish(res);
                } catch (e) {
                    const reason = 'The pinned file was moved, deleted, or is on a drive that is not connected.';
                    if (fileActions.get(p.path) === 'run') refuseLaunch(nameOf(p), reason);
                    else notify(`${nameOf(p)} is not available`, reason);
                    return;
                }
                const facts = fileFacts(info, p.path);
                const act = (head) => {
                    if (disposed) return;
                    const action = fileAction({ ...facts, head });
                    fileActions.set(p.path, action);
                    try {
                        if (action === 'run' && isElf(head, facts.size)) {
                            // A program or AppImage starts through the Core, whose
                            // exec never hands a file to /bin/sh (runFileOnCore).
                            runFileOnCore(p.path, nameOf(p)).then((ok) => {
                                if (ok && !disposed) markLaunching(p);
                            });
                        } else if (action === 'run') {
                            // A shell script whose #! line names a shell: the kernel
                            // starts that shell, so there is no ENOEXEC to fall back
                            // from. One argv element: the name is only a name.
                            ctx.spawnDetached([p.path], nameOf(p));
                            markLaunching(p);
                        } else if (action === 'not-executable') {
                            refuseLaunch(nameOf(p),
                                'The AppImage is not marked as executable. In Files, open its Properties and allow it to run as a program.');
                        } else if (action === 'not-a-program') {
                            refuseLaunch(nameOf(p), 'The file is not an AppImage program.');
                        } else if (action === 'other-machine') {
                            refuseLaunch(nameOf(p), 'It is built for another kind of computer.');
                        } else if (action === 'unsupported') {
                            notify(`Could not open ${nameOf(p)}`, 'It is not a file or folder that can be opened.');
                        } else {
                            // Its default app, resolved and spawned by the host.
                            ctx.openUri(file.get_uri(), { contentType: facts.contentType || null });
                        }
                    } catch (e) {
                        ctx.logError(e, `pinned-dock: could not open ${nameOf(p)}`);
                    }
                };
                if (needsHead(facts)) readHead(file, iconCancel, act);
                else act(null);
            });
    };

    // An app pin's recorded `exec` runs only when it is an executable ELF program
    // for this machine (isElf), and then through the Core (runFileOnCore), whose
    // exec never hands a file to /bin/sh. Checked asynchronously, like a file pin.
    const runExec = (p) => {
        const file = Gio.File.new_for_path(p.exec);
        file.query_info_async('standard::type,standard::size,access::can-execute', Gio.FileQueryInfoFlags.NONE,
            GLib.PRIORITY_DEFAULT, iconCancel, (f, res) => {
                if (disposed) return;
                let info = null;
                try { info = f.query_info_finish(res); } catch (e) { /* gone */ }
                const refuse = () => {
                    ctx.log(`pinned-dock: not starting '${p.app}': its recorded program is not an executable ELF file`);
                    refuseLaunch(p.app,
                        'The program this pin starts is missing or is not a program. Re-pin it while the app is running.');
                };
                if (!info || !needsHead({
                    fileType: info.get_file_type(), canExecute: info.get_attribute_boolean('access::can-execute'),
                })) {
                    refuse();
                    return;
                }
                readHead(file, iconCancel, (head) => {
                    if (disposed) return;
                    if (!isElf(head, info.get_size())) {
                        refuse();
                        return;
                    }
                    runFileOnCore(p.exec, p.app).then((ok) => {
                        if (ok && !disposed) markLaunching(p);
                    });
                });
            });
    };

    // Every launch goes through the host's launchers (ctx.launchApp & co, see
    // workspace-launcher/apps.js): stdio detached from the session log (one chatty app
    // used to fill the disk), the layer-shell preload stripped (it crashes GTK2/3
    // apps), spawned on the Core rather than DBus-activated on a host session, and
    // into app.slice so a compositor restart cannot take the app down. The dock
    // used to keep its own /dev/null and launch through GIO, which detached the
    // stdio and nothing else.
    const launch = (p) => {
        try {
            if (p.kind === 'app') {
                const info = desktopAppInfo(p.app, { fresh: true });
                if (info) {
                    ctx.launchApp(info);
                    markLaunching(p);
                    return;
                }
                // No .desktop (an AppImage, a self-contained binary): fall back to
                // the command recorded when the app was pinned. Without this the
                // click did nothing at all and only logged (user report: a pinned
                // AppImage would not start).
                // `exec` is one absolute executable path — $APPIMAGE or the process's
                // /proc exe, recorded by the taskbar's pin — never a command line.
                if (p.exec) {
                    runExec(p);
                    return;
                }
                ctx.log(`pinned-dock: no .desktop and no exec recorded for '${p.app}'`);
                refuseLaunch(p.app, 'This pin has no launch command. Re-pin it while the app is running.');
                return;
            }
            launchFile(p);
        } catch (e) {
            ctx.logError(e, `pinned-dock: launch failed for ${nameOf(p)}`);
        }
    };

    // app_id -> { count, focused } from org.workspacedesktop.Windows1, by windowKeys:
    // window app_ids and .desktop ids differ in case and suffix across toolkits, and
    // GTK 3 sends the name of the program.
    let wins = [];
    let runningByApp = new Map();
    // Raw hover timers, cancelled on teardown so none fire into a disposed tree.
    const hoverTimers = new Set();
    if (ctx.onCleanup) ctx.onCleanup(() => {
        for (const id of hoverTimers) { try { GLib.source_remove(id); } catch (e) { /* fired */ } }
        hoverTimers.clear();
    });
    // The indicator areas of the current render, redrawn when the running state
    // changes; a window-list update never rebuilds the pins themselves.
    let indicators = [];
    // Open hover lists, popover to refill function. A list built from an older
    // window list would show closed windows and activate ids that no longer exist.
    const hoverLists = new Map();
    const refreshHoverLists = () => {
        for (const refill of [...hoverLists.values()]) refill();
    };
    let disposed = false;
    const refresher = makeRefresher({
        schedule: (run) => ctx.timeoutAdd(0, () => {
            run();
            return GLib.SOURCE_REMOVE;
        }),
        fetch: (done) => Gio.DBus.session.call(
            'org.workspacedesktop.Core',
            '/org/workspacedesktop/Windows',
            'org.freedesktop.DBus.Properties',
            'Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Windows1', 'Windows']),
            new GLib.VariantType('(v)'),
            Gio.DBusCallFlags.NONE,
            -1,
            null,
            (conn, res) => {
                try {
                    if (disposed) return;
                    const [v] = conn.call_finish(res).deepUnpack();
                    wins = v.deepUnpack().map((wv) => {
                        const w = wv.deepUnpack?.() ?? wv;
                        const get = (k) => w[k]?.deepUnpack?.() ?? w[k];
                        return { id: get('id'), app_id: get('app_id'), pid: get('pid'), title: get('title'), focused: get('focused') === true };
                    });
                    const map = runningOf(wins, windowKeys(pins));
                    // A window appeared for something we started: drop its spinner.
                    // A file pin's window can't be matched by app id, so any app
                    // that was not running before clears every file pin's spinner.
                    const newApp = [...map.keys()].some((k) => !runningByApp.has(k));
                    let cleared = false;
                    for (const key of [...launching.keys()]) {
                        if (opened(key, map)
                            || (key.startsWith('file:') && newApp)) {
                            clearLaunching(key);
                            cleared = true;
                        }
                    }
                    if (cleared) {
                        runningByApp = map;
                        refreshHoverLists();
                        render();
                        return;
                    }
                    // A geometry change of a window: nothing the dock keeps.
                    if (sameRunning(map, runningByApp)) return;
                    // A title change: the hover list reads it, the indicators do not.
                    const redraw = indicatorKey(map) !== indicatorKey(runningByApp);
                    runningByApp = map;
                    refreshHoverLists();
                    if (redraw) for (const area of indicators) area.queue_draw();
                } catch (e) {
                    /* Core gone mid-call: keep the last state */
                } finally {
                    done();
                }
            }
        ),
    });
    ctx.onCleanup(() => {
        disposed = true;
        refresher.dispose();
    });
    const readWindows = () => refresher.request();
    try {
        const WinProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.workspacedesktop.Windows1"><signal name="Changed"/></interface></node>`);
        const wp = WinProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Windows');
        ctx.subscribeSignal(wp, 'Changed', readWindows);
        readWindows();
    } catch (e) {
        ctx.logError(e, 'pinned-dock: window-state subscription failed (indicators stay off)');
    }

    const render = () => {
        box.set_orientation(vertical() ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL);
        // Removing a button does not close its popover or emit 'closed'. popdown()
        // does, and the 'closed' handler unparents it. The delete covers a popover
        // that never mapped, which emits no 'closed'.
        for (const pop of [...hoverLists.keys()]) {
            pop.popdown();
            hoverLists.delete(pop);
        }
        for (let c = box.get_first_child(); c; c = box.get_first_child()) box.remove(c);
        box._magHover = null;
        if (magnify) setMagnifyEdge(box, ctx.barEdge, iconSide());
        indicators = [];
        rendered = settings.reverse ? [...pins].reverse() : pins;
        // Which pin a window belongs to depends on the pins too.
        runningByApp = runningOf(wins, windowKeys(pins));
        for (const p of rendered) {
            const btn = new Gtk.Button();
            btn.add_css_class('flat');
            btn.add_css_class('taskbar-item'); // same square metrics as the taskbar
            const side = sizeDockButton({ Gtk }, btn, ctx);
            const img = Gtk.Image.new_from_gicon(iconOf(p));
            if (p.kind === 'file') fileIcon(p, (icon) => img.set_from_gicon(icon));
            img.set_pixel_size(dockIconSize(side, magnify));
            // A bar too thin to fit a grown icon gets plain ones.
            if (magnify && magnifyFit(side)) attachMagnify(Gtk, box, btn, img);
            const overlay = new Gtk.Overlay();
            overlay.set_child(img);
            const isLaunching = launching.has(pinKey(p));
            if (isLaunching) {
                img.set_opacity(0.35);
                const spin = new Gtk.Spinner({
                    halign: Gtk.Align.CENTER,
                    valign: Gtk.Align.CENTER,
                    can_target: false,
                });
                spin.start();
                overlay.add_overlay(spin);
            }
            const appKey = p.kind === 'app' ? pinAppKey(p) : null;
            const indicator = makeIndicator({ Gtk, GLib }, () => {
                const st = appKey ? runningByApp.get(appKey) : null;
                const { position, focused, running } = marks();
                return {
                    running: !!st,
                    focused: !!st?.focused,
                    count: st?.count || 0,
                    position,
                    styleFocused: focused,
                    styleRunning: running,
                };
            });
            overlay.add_overlay(indicator);
            indicators.push(indicator);
            btn.set_child(overlay);
            btn.set_tooltip_text(tooltipOf(p));
            btn.connect('clicked', () => {
                const st = appKey ? runningByApp.get(appKey) : null;
                if (st && st.ids.length) {
                    // Focus the app; if it is already focused, cycle its
                    // windows — cursor derived from the FOCUSED id, which
                    // survives runningByApp refreshes.
                    const next = st.focused && st.ids.length > 1
                        ? st.ids[(st.ids.indexOf(st.focusedId) + 1) % st.ids.length]
                        : st.ids[0];
                    Gio.DBus.session.call(
                        'org.workspacedesktop.Core',
                        '/org/workspacedesktop/Windows',
                        'org.workspacedesktop.Windows1',
                        'Activate',
                        new GLib.Variant('(uu)', [next, 0]),
                        null,
                        Gio.DBusCallFlags.NONE,
                        -1,
                        null,
                        (conn, res) => {
                            try { conn.call_finish(res); } catch (e) {
                                ctx.logError(e, 'pinned-dock: Activate failed');
                            }
                        }
                    );
                    return;
                }
                launch(p);
            });
            if (appKey) {
                // The list is a child of the button on a surface of its own. Without
                // a limit the pointer over the list counts as over the button.
                const hover = new Gtk.EventControllerMotion({
                    propagation_limit: Gtk.PropagationLimit.NONE,
                });
                let hoverTimer = 0;
                const cancel = () => {
                    if (hoverTimer) GLib.source_remove(hoverTimer);
                    hoverTimers.delete(hoverTimer);
                    hoverTimer = 0;
                };
                const later = (ms, fn) => {
                    cancel();
                    const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
                        hoverTimers.delete(id);
                        hoverTimer = 0;
                        fn();
                        return GLib.SOURCE_REMOVE;
                    });
                    hoverTimer = id;
                    hoverTimers.add(id);
                };
                hover.connect('enter', () => {
                    if (btn._hoverPop) {
                        cancel();
                        return;
                    }
                    later(350, () => {
                        const st2 = runningByApp.get(appKey);
                        if (!st2 || !st2.ids.length) return;
                        const pop = barPopover(Gtk, { autohide: false });
                        pop.set_position(positionAway(Gtk, ctx.barEdge));
                        pop.add_css_class('workspace-menu');
                        const vbox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
                        // Rows from the current window list. A change that leaves
                        // this app's windows and titles alone keeps the rows.
                        let shown = '';
                        const fill = () => {
                            const st3 = runningByApp.get(appKey);
                            if (!st3 || !st3.ids.length) {
                                pop.popdown();
                                return;
                            }
                            const key = JSON.stringify([st3.ids, st3.titles]);
                            if (key === shown) return;
                            shown = key;
                            for (let c = vbox.get_first_child(); c; c = vbox.get_first_child()) vbox.remove(c);
                            for (const [wi, id] of st3.ids.entries()) {
                                const title = (st3.titles && st3.titles[wi]) || `${nameOf(p)} · window ${wi + 1}`;
                                const rowB = new Gtk.Button({ label: title.slice(0, 48) });
                                rowB.add_css_class('flat');
                                rowB.connect('clicked', () => {
                                    pop.popdown();
                                    Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Windows',
                                        'org.workspacedesktop.Windows1', 'Activate',
                                        new GLib.Variant('(uu)', [id, 0]), null,
                                        Gio.DBusCallFlags.NONE, -1, null, (c, r) => {
                                            try { c.call_finish(r); } catch (e) { /* gone */ }
                                        });
                                });
                                vbox.append(rowB);
                            }
                        };
                        fill();
                        pop.set_child(vbox);
                        pop.set_parent(btn);
                        hoverLists.set(pop, fill);
                        pop.connect('closed', () => {
                            hoverLists.delete(pop);
                            pop.unparent();
                            btn.has_tooltip = true;
                            if (btn._hoverPop === pop) btn._hoverPop = null;
                        });
                        // The name of the icon would cover the list.
                        btn.has_tooltip = false;
                        pop.popup();
                        btn._hoverPop = pop;
                    });
                });
                // Time to cross the gap between the dock and the list.
                hover.connect('leave', () => {
                    if (btn._hoverPop) later(300, () => btn._hoverPop?.popdown());
                    else cancel();
                });
                btn.add_controller(hover);
            }
            const mid = new Gtk.GestureClick({ button: 2 });
            mid.connect('released', () => launch(p)); // middle-click: NEW instance
            btn.add_controller(mid);
            box.append(btn);
        }
        ctx.itemsChanged?.();
    };

    const load = () => {
        pins = readPins();
        pruneFileIcons();
        fileIcons.clear(); // a re-pinned path may be a different file now
        fileActions.clear();
        render();
    };
    // First run only (no pins.json yet, checked ONCE at startup — not from
    // monitor-driven reloads, so deleting the file later clears the dock
    // instead of re-seeding, and the seed's own write can't loop the
    // monitor): seed from the placement's `settings.defaults` (desktop ids).
    // Presets ship a sensible dock; the user's pin edits win forever after.
    // Aliases of the same app (distro/snap/flatpak ids) dedupe by display
    // name so one Firefox never becomes three pins.
    if (!GLib.file_test(pinsPath, GLib.FileTest.EXISTS)
        && Array.isArray(ctx.settings?.defaults)) {
        const seeded = [];
        const seenIds = new Set();
        const seenNames = new Set();
        for (const raw of ctx.settings.defaults) {
            if (typeof raw !== 'string') continue;
            const id = raw.endsWith('.desktop') ? raw.slice(0, -8) : raw;
            if (!id || id.includes('/') || seenIds.has(id)) continue;
            seenIds.add(id);
            // DesktopAppInfo.new returns null for missing ids (no throw).
            const info = Gio.DesktopAppInfo.new(`${id}.desktop`);
            if (!info) continue;
            const name = info.get_display_name() || id;
            if (seenNames.has(name)) continue;
            seenNames.add(name);
            seeded.push({ kind: 'app', app: id });
        }
        if (seeded.length) {
            pins = seeded;
            if (!writePins()) {
                // Persist failed: keep this session's seed on screen — load()
                // would read the MISSING file and wipe it to an empty dock.
                // (The next start simply retries the seed.)
                render();
            } else {
                load();
            }
        } else {
            load();
        }
    } else {
        load();
    }

    // External writers (the taskbar's "Pin <app>", hand edits) apply live. dataDir is
    // created on first access by ctx, so the monitor always has a directory to watch.
    try {
        const monitor = Gio.File.new_for_path(ctx.dataDir).monitor_directory(
            Gio.FileMonitorFlags.WATCH_MOVES,
            null
        );
        let debounce = 0;
        let settingsTouched = false;
        ctx.connect(monitor, 'changed', (_m, f, other, event) => {
            // touchedNames also matches a temp file renamed onto pins.json, which
            // is how the taskbar and GLib.file_set_contents write it.
            const hit = touchedNames(['pins.json', 'settings.json'], f, other, event);
            if (!hit.length) return;
            if (hit.includes('settings.json')) settingsTouched = true;
            if (debounce) ctx.timeoutRemove(debounce);
            debounce = ctx.timeoutAdd(150, () => {
                debounce = 0;
                const before = JSON.stringify([pins, settings]);
                if (settingsTouched) readSettings();
                settingsTouched = false;
                const next = readPins();
                // Our own writes come back through this monitor too. Skip the
                // rebuild when nothing changed, so an open hover list stays open.
                if (JSON.stringify([next, settings]) === before) return GLib.SOURCE_REMOVE;
                pins = next;
                pruneFileIcons();
                render();
                return GLib.SOURCE_REMOVE;
            });
        });
        ctx.onCleanup(() => monitor.cancel());
    } catch (e) {
        ctx.logError(e, 'pinned-dock: could not watch pins.json (pin adds need a reload)');
    }
    try {
        GLib.mkdir_with_parents(taskbarDir, 0o755);
        const monitor = Gio.File.new_for_path(taskbarDir).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
        ctx.connect(monitor, 'changed', (_m, f, other, event) => {
            if (!touchedNames(['settings.json'], f, other, event).length) return;
            pickedMarks = pickedIndicators(GLib, taskbarSettings);
            for (const area of indicators) area.queue_draw();
        });
        ctx.onCleanup(() => monitor.cancel());
    } catch (e) {
        ctx.logError(e, 'pinned-dock: could not watch the taskbar (a new choice of marks needs a reload)');
    }

    const pinAt = (x, y) => dockItemAt(box, rendered, vertical(), x, y);

    // Append pins for these local paths (non-local files have none and are
    // skipped), keeping the ones already pinned where they are.
    // Read, merge and write through pins.js, so a pin the taskbar or the desktop
    // icons added a moment ago is kept. When the write fails, nothing changes.
    const pinPaths = (paths) => {
        const add = paths.slice(0, MAX_DROP).map((path) => (path ? pinForPath(path) : null));
        if (!addPins(pinsPath, add)) {
            // Nothing new to pin, or the write failed.
            if (add.some((pin) => pin && !pins.some((q) => pinIdentity(q) === pinIdentity(pin)))) {
                ctx.log('pinned-dock: could not add the pins: pins.json is full or could not be written');
            }
            return;
        }
        pins = readPins();
        render();
    };

    const pickFile = (folder = false) => {
        try {
            const dialog = new Gtk.FileDialog({ title: folder ? 'Pin a folder to the dock' : 'Pin a file to the dock' });
            const finish = (d, res) => {
                try {
                    const file = folder ? d.select_folder_finish(res) : d.open_finish(res);
                    pinPaths([file && file.get_path()]);
                } catch (e) {
                    // dismissed — not an error
                }
            };
            if (folder) dialog.select_folder(null, null, finish);
            else dialog.open(null, null, finish);
        } catch (e) {
            ctx.logError(e, 'pinned-dock: file dialog failed');
        }
    };

    // Files and folders dragged here from the file manager (or the desktop) are
    // pinned. COPY only: a MOVE could let the drag source delete what it thinks
    // was moved, and pinning moves nothing.
    try {
        const drop = Gtk.DropTarget.new(Gdk.FileList.$gtype, Gdk.DragAction.COPY);
        drop.connect('drop', (_t, value) => {
            try {
                const files = value?.get_files?.() ?? [];
                pinPaths(files.slice(0, MAX_DROP).map((f) => f.get_path()));
                return true;
            } catch (e) {
                ctx.logError(e, 'pinned-dock: could not pin the dropped files');
                return false;
            }
        });
        box.add_controller(drop);
    } catch (e) {
        ctx.logError(e, 'pinned-dock: no drop target (pin files with the chooser)');
    }

    // Icons re-stack when the bar moves to/from a side edge.
    ctx.onBarChanged(() => render());

    // An app installed, removed or edited: a pin's icon and name come from its
    // .desktop entry, so rebuild the pins. A window that opened before its app was
    // known ends the spinner of its pin now.
    onAppsChanged(ctx, () => {
        const running = runningOf(wins, windowKeys(pins));
        for (const key of [...launching.keys()]) if (opened(key, running)) clearLaunching(key);
        render();
    });

    // Flow toggle: normal follows the bar (top-down / left-to-right), reverse anchors
    // the other way (bottom-up / right-to-left) — Ubuntu-dock top-down is a left bar
    // with normal flow.
    const directionEntry = () => ({
        label: 'Reverse order',
        checked: !!settings.reverse,
        activate: () => {
            settings.reverse = !settings.reverse;
            writeSettings();
            render();
        },
    });

    return {
        widget: box,
        contextMenu: (x, y) => {
            const p = pinAt(typeof x === 'number' ? x : -1, typeof y === 'number' ? y : -1);
            if (p) {
                const entries = [
                    // A file has no windows of its own: it opens (or runs) again.
                    {
                        label: p.kind === 'app' ? 'New window' : (fileActions.get(p.path) === 'run' ? 'Run' : 'Open'),
                        activate: () => launch(p),
                    },
                ];
                const st = p.kind === 'app' ? runningByApp.get(pinAppKey(p)) : null;
                if (st && st.ids.length) {
                    entries.push({
                        label: `Quit ${nameOf(p)}`,
                        activate: () => {
                            for (const id of st.ids) {
                                Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Windows',
                                    'org.workspacedesktop.Windows1', 'Close',
                                    new GLib.Variant('(u)', [id]), null,
                                    Gio.DBusCallFlags.NONE, -1, null, (c, r) => {
                                        try { c.call_finish(r); } catch (e) { /* gone already */ }
                                    });
                            }
                        },
                    });
                }
                if (p.kind === 'app') {
                    entries.push({
                        label: 'App info…',
                        activate: () => {
                            try {
                                const root = GLib.getenv('WORKSPACE_ROOT');
                                const script = root
                                    ? GLib.build_filenamev([root, 'workspace-settings', 'run-settings.sh'])
                                    : null;
                                // Outside the bar's cgroup, so a bar restart leaves
                                // it open; run-settings.sh adds its own preload.
                                if (script) ctx.spawnDetached([script, 'apps'], 'pinned-dock: App Info');
                            } catch (e) { ctx.logError(e, 'pinned-dock: app info'); }
                        },
                    });
                }
                entries.push({
                    label: `Unpin ${nameOf(p)}`,
                    activate: () => {
                        // Read, change and write the file, like pinPaths, so a pin
                        // another process added a moment ago stays. A pin shown but
                        // not in the file (a first-run seed that could not be
                        // written) just leaves the screen.
                        if (removePin(pinsPath, p)) pins = readPins();
                        else if (!isPinned(pinsPath, p)) pins = pins.filter((q) => q !== p);
                        else return;
                        pruneFileIcons();
                        render();
                    },
                });
                entries.push(directionEntry());
                return entries;
            }
            return [
                { label: 'Pin a file…', activate: () => pickFile(false) },
                { label: 'Pin a folder…', activate: () => pickFile(true) },
                directionEntry(),
            ];
        },
    };
}

export function disable() {
    // Monitors/timers were ctx-tracked; nothing else to free.
}
