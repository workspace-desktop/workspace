// Pinned dock — pinned APPS and FILES as square icons, Ubuntu-dock style.
//
//  - an app pin (`{ kind: 'app', app: '<app_id>' }`) launches its .desktop entry
//  - a file pin (`{ kind: 'file', path }`) runs the file if it's executable (AppImages,
//    scripts) and otherwise opens it with the file's associated application
//  - everything launches INSIDE the shell: the bar's WAYLAND_DISPLAY points at the
//    Core's socket and children inherit it
//
// Pins live in `<dataDir>/pins.json` — deliberately this extension's ctx.dataDir, so
// the taskbar's "Pin <app>" (which appends to the same file by uuid) needs no other
// channel; a file monitor makes external writes (taskbar, hand edits) apply live.
// Right-click a pin to unpin it; right-click the dock's padding to pin a new file via
// a file chooser.

import {
    makeIndicator,
    normalizeIndicators,
} from '../../indicators.js';
import { appIcon, appInfoMonitor, desktopAppInfo } from '../../appinfo.js';
import { idKey, indicatorKey, makeRefresher, runningByApp as runningOf, sameRunning } from '../../winlist.js';
import { touchedNames } from '../../filewatch.js';
import { attachMagnify, dockIconSize, installMagnifyCss, magnifyFit, setMagnifyEdge } from '../../magnify.js';

export function enable(ctx) {
    const { Gtk, Gdk, Gio, GLib } = ctx;

    // The square-icon metrics are shared dock chrome; whichever dock-family extension
    // enables first installs them (display-guarded — module state resets on reload).
    const display = Gdk.Display.get_default();
    if (display && !display._theshellDockCssInstalled) {
        display._theshellDockCssInstalled = true;
        const css = new Gtk.CssProvider();
        css.load_from_string(
            // CONCENTRIC corners: the Garden dock capsule is radius 18 with an
            // ~8px content inset, so tiles nested inside round at 18-8=10 —
            // nested curves share a center instead of fighting (the generic
            // bar-button pill radius is overridden here on purpose).
            '.taskbar-item { padding: 4px; min-width: 16px; min-height: 16px; border-radius: 10px; }' +
                '.taskbar-active { border-bottom: 2px solid rgba(80,110,255,0.95); }' +
                '.taskbar-active-v { border-left: 2px solid rgba(80,110,255,0.95); }'
        );
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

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
    let settings = { reverse: false, indicators: normalizeIndicators(ctx.settings?.indicators) };
    const readSettings = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(settingsPath);
            const parsed = ok ? JSON.parse(new TextDecoder().decode(bytes)) : null;
            settings = {
                reverse: parsed?.reverse === true,
                indicators: normalizeIndicators(parsed?.indicators ?? ctx.settings?.indicators),
            };
        } catch (e) {
            // missing/corrupt -> defaults, never a crash
            settings = { reverse: false, indicators: normalizeIndicators(ctx.settings?.indicators) };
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

    const vertical = () => ctx.barEdge === 'left' || ctx.barEdge === 'right';

    // Icon squares scale with the bar: nearly as wide as the bar itself (3px breathing
    // room each side), so a dock gets big Ubuntu-style icons at NORMAL widths — the
    // square, the glyph and the button chrome must not each take their own bite, or a
    // 48px bar ends up with ~30px artwork. size:0 (natural thickness) falls back to a
    // comfortable dock default.
    const iconSide = () => Math.max(20, (ctx.barSize > 0 ? ctx.barSize : 48) - 6);

    const readPins = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(pinsPath);
            if (!ok) return [];
            const parsed = JSON.parse(new TextDecoder().decode(bytes));
            if (!Array.isArray(parsed)) return [];
            return parsed.filter(
                (p) =>
                    p &&
                    ((p.kind === 'app' && typeof p.app === 'string') ||
                        (p.kind === 'file' && typeof p.path === 'string'))
            );
        } catch (e) {
            return []; // missing/corrupt file → empty dock, never a crash
        }
    };
    const writePins = () => {
        try {
            GLib.file_set_contents(pinsPath, `${JSON.stringify(pins, null, 2)}\n`);
            return true;
        } catch (e) {
            ctx.logError(e, 'pinned-dock: could not write pins.json');
            return false;
        }
    };

    const nameOf = (p) => {
        if (p.kind === 'app') {
            const info = desktopAppInfo(p.app);
            return (info && info.get_display_name()) || p.app;
        }
        return GLib.path_get_basename(p.path);
    };

    const iconOf = (p) => {
        if (p.kind === 'app') return appIcon(p.app);
        try {
            const f = Gio.File.new_for_path(p.path);
            const info = f.query_info('standard::content-type', Gio.FileQueryInfoFlags.NONE, null);
            const icon = Gio.content_type_get_icon(info.get_content_type() || 'application/octet-stream');
            if (icon) return icon;
        } catch (e) {
            // fall through — a dangling pin still shows a generic icon
        }
        return Gio.ThemedIcon.new_from_names(['text-x-generic']);
    };

    // --- launch feedback -----------------------------------------------------
    // Starting an app can take seconds with no cursor or progress anywhere (user
    // report). The icon dims and shows a spinner until its window appears, or
    // until the attempt times out.
    const LAUNCH_TIMEOUT_MS = 20000;
    const launching = new Map(); // pin key -> timer id
    const pinKey = (p) => (p.kind === 'app' ? `app:${idKey(p.app)}` : `file:${p.path}`);
    const markLaunching = (p) => {
        const key = pinKey(p);
        if (launching.has(key)) return;
        const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, LAUNCH_TIMEOUT_MS, () => {
            launching.delete(key);
            render();
            return GLib.SOURCE_REMOVE;
        });
        launching.set(key, id);
        render();
    };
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

    const isExecutable = (path) => {
        try {
            const f = Gio.File.new_for_path(path);
            const info = f.query_info('access::can-execute,standard::content-type', Gio.FileQueryInfoFlags.NONE, null);
            if (info.get_attribute_boolean('access::can-execute')) {
                const ct = info.get_content_type() || '';
                // Directories are "executable" but must open in the file manager.
                return !ct.startsWith('inode/');
            }
        } catch (e) {
            // treat unreadable as non-executable
        }
        return false;
    };

    // Every launch goes through the host's launchers (ctx.launchApp & co, see
    // the-launcher/apps.js): stdio detached from the session log (one chatty app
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
                    ctx.spawnDetached([p.exec], p.app);
                    markLaunching(p);
                    return;
                }
                ctx.log(`pinned-dock: no .desktop and no exec recorded for '${p.app}'`);
                notify(
                    `Could not start ${p.app}`,
                    'This pin has no launch command. Re-pin it while the app is running.'
                );
                return;
            }
            if (isExecutable(p.path)) {
                // AppImages, scripts, binaries: run the file itself.
                ctx.spawnDetached([p.path], nameOf(p));
                markLaunching(p);
            } else {
                // Any other file: its associated application, resolved and spawned
                // by the host (a document viewer floods session.log as well as any app).
                ctx.openUri(Gio.File.new_for_path(p.path).get_uri());
            }
        } catch (e) {
            ctx.logError(e, `pinned-dock: launch failed for ${nameOf(p)}`);
        }
    };

    // app_id -> { count, focused } from org.theshell.Windows1. Fuzzy id match:
    // window app_ids and .desktop ids differ in case/suffix across toolkits.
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
            'org.theshell.Core',
            '/org/theshell/Windows',
            'org.freedesktop.DBus.Properties',
            'Get',
            new GLib.Variant('(ss)', ['org.theshell.Windows1', 'Windows']),
            new GLib.VariantType('(v)'),
            Gio.DBusCallFlags.NONE,
            -1,
            null,
            (conn, res) => {
                try {
                    if (disposed) return;
                    const [v] = conn.call_finish(res).deepUnpack();
                    const wins = v.deepUnpack().map((wv) => {
                        const w = wv.deepUnpack?.() ?? wv;
                        const get = (k) => w[k]?.deepUnpack?.() ?? w[k];
                        return { id: get('id'), app_id: get('app_id'), title: get('title'), focused: get('focused') === true };
                    });
                    const map = runningOf(wins);
                    // A window appeared for something we started: drop its spinner.
                    let cleared = false;
                    for (const key of [...launching.keys()]) {
                        if (key.startsWith('app:') && map.has(key.slice(4))) {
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
<node><interface name="org.theshell.Windows1"><signal name="Changed"/></interface></node>`);
        const wp = WinProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Windows');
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
        for (const p of rendered) {
            const btn = new Gtk.Button();
            btn.add_css_class('flat');
            btn.add_css_class('taskbar-item'); // same square metrics as the taskbar
            // Stay square: the slot box stretches children across the bar's thickness,
            // which turns icons into wide rows on a thick dock.
            btn.set_halign(Gtk.Align.CENTER);
            btn.set_valign(Gtk.Align.CENTER);
            const side = iconSide();
            const img = Gtk.Image.new_from_gicon(iconOf(p));
            img.set_pixel_size(dockIconSize(side, magnify));
            btn.set_size_request(side, side);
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
            const appKey = p.kind === 'app' ? idKey(p.app) : null;
            const indicator = makeIndicator({ Gtk, GLib }, () => {
                const st = appKey ? runningByApp.get(appKey) : null;
                return {
                    running: !!st,
                    focused: !!st?.focused,
                    count: st?.count || 0,
                    position: settings.indicators.position,
                    styleFocused: settings.indicators.focused,
                    styleRunning: settings.indicators.running,
                };
            });
            overlay.add_overlay(indicator);
            indicators.push(indicator);
            btn.set_child(overlay);
            btn.set_tooltip_text(nameOf(p));
            btn.connect('clicked', () => {
                const st = appKey ? runningByApp.get(appKey) : null;
                if (st && st.ids.length) {
                    // Focus the app; if it is already focused, cycle its
                    // windows — cursor derived from the FOCUSED id, which
                    // survives runningByApp refreshes (Sol review).
                    const next = st.focused && st.ids.length > 1
                        ? st.ids[(st.ids.indexOf(st.focusedId) + 1) % st.ids.length]
                        : st.ids[0];
                    Gio.DBus.session.call(
                        'org.theshell.Core',
                        '/org/theshell/Windows',
                        'org.theshell.Windows1',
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
                const hover = new Gtk.EventControllerMotion();
                let hoverTimer = 0;
                hover.connect('enter', () => {
                    if (hoverTimer) { GLib.source_remove(hoverTimer); hoverTimers.delete(hoverTimer); }
                    let hid;
                    hoverTimer = 0;
                    hid = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 350, () => {
                        hoverTimers.delete(hid);
                        hoverTimer = 0;
                        const st2 = runningByApp.get(appKey);
                        if (!st2 || !st2.ids.length) return GLib.SOURCE_REMOVE;
                        const pop = new Gtk.Popover({ autohide: false, has_arrow: true });
                        pop.add_css_class('theshell-menu');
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
                                    Gio.DBus.session.call('org.theshell.Core', '/org/theshell/Windows',
                                        'org.theshell.Windows1', 'Activate',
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
                            if (btn._hoverPop === pop) btn._hoverPop = null;
                        });
                        pop.popup();
                        btn._hoverPop = pop;
                        return GLib.SOURCE_REMOVE;
                    });
                    hoverTimer = hid;
                    hoverTimers.add(hid);
                });
                hover.connect('leave', () => {
                    if (hoverTimer) {
                        GLib.source_remove(hoverTimer);
                        hoverTimers.delete(hoverTimer);
                        hoverTimer = 0;
                    }
                    if (btn._hoverPop) {
                        btn._hoverPop.popdown();
                        btn._hoverPop = null;
                    }
                });
                btn.add_controller(hover);
            }
            const mid = new Gtk.GestureClick({ button: 2 });
            mid.connect('released', () => launch(p)); // middle-click: NEW instance
            btn.add_controller(mid);
            box.append(btn);
        }
    };

    const load = () => {
        pins = readPins();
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
                render();
                return GLib.SOURCE_REMOVE;
            });
        });
        ctx.onCleanup(() => monitor.cancel());
    } catch (e) {
        ctx.logError(e, 'pinned-dock: could not watch pins.json (pin adds need a reload)');
    }

    // Which pin sits at the click, along the bar's MAIN axis (y on a vertical bar) —
    // indexed into `rendered`, the on-screen order.
    const pinAt = (x, y) => {
        const vert = vertical();
        const p = vert ? y : x;
        let i = 0;
        for (let c = box.get_first_child(); c; c = c.get_next_sibling()) {
            const [ok, b] = c.compute_bounds(box);
            const lo = ok ? (vert ? b.get_y() : b.get_x()) : 0;
            const len = ok ? (vert ? b.get_height() : b.get_width()) : 0;
            if (ok && p >= lo && p <= lo + len) return rendered[i];
            i += 1;
        }
        return null;
    };

    const pickFile = () => {
        try {
            const dialog = new Gtk.FileDialog({ title: 'Pin a file to the dock' });
            dialog.open(null, null, (d, res) => {
                try {
                    const file = d.open_finish(res);
                    const path = file && file.get_path();
                    if (path && !pins.some((q) => q.kind === 'file' && q.path === path)) {
                        pins.push({ kind: 'file', path });
                        writePins();
                        render();
                    }
                } catch (e) {
                    // dismissed — not an error
                }
            });
        } catch (e) {
            ctx.logError(e, 'pinned-dock: file dialog failed');
        }
    };

    // Icons re-stack when the bar moves to/from a side edge.
    ctx.onBarChanged(() => render());

    // An app installed, removed or edited: a pin's icon and name come from its
    // .desktop entry, so rebuild the pins. Installs come in bursts: one rebuild.
    const apps = appInfoMonitor();
    if (apps) {
        let pending = 0;
        ctx.connect(apps, 'changed', () => {
            if (pending) return;
            pending = ctx.timeoutAdd(250, () => {
                pending = 0;
                render();
                return GLib.SOURCE_REMOVE;
            });
        });
    }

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
                    { label: 'New window', activate: () => launch(p) },
                ];
                const st = p.kind === 'app' ? runningByApp.get(idKey(p.app)) : null;
                if (st && st.ids.length) {
                    entries.push({
                        label: `Quit ${nameOf(p)}`,
                        activate: () => {
                            for (const id of st.ids) {
                                Gio.DBus.session.call('org.theshell.Core', '/org/theshell/Windows',
                                    'org.theshell.Windows1', 'Close',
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
                                const root = GLib.getenv('THESHELL_ROOT');
                                const script = root
                                    ? GLib.build_filenamev([root, 'the-settings', 'run-settings.sh'])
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
                        pins = pins.filter((q) => q !== p);
                        writePins();
                        render();
                    },
                });
                entries.push(directionEntry());
                return entries;
            }
            return [{ label: 'Pin a file…', activate: () => pickFile() }, directionEntry()];
        },
    };
}

export function disable() {
    // Monitors/timers were ctx-tracked; nothing else to free.
}
