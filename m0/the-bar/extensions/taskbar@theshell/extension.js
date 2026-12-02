// Taskbar — the SHELL's running windows (org.theshell.Windows1), one square icon per
// window: tooltip shows the title, click focuses it (the Core switches workspaces
// first when it lives elsewhere), the active window carries an accent underline.
// Right-click an icon (routed through the bar's item context menu): pin its app to
// the pinned dock (entry hidden when that extension isn't on the bar) or close it.
//
// Windows1 may be absent (older Core, bus down): the taskbar renders nothing and
// retries on the Core's Ready signal — never an error the user has to care about.

// Pins are SHARED state with pinned-dock@theshell: one JSON file in that extension's
// dataDir (both sides hardcode the uuid, which is the stable contract). This side only
// APPENDS app pins; the dock owns rendering/unpinning and watches the file.
const PINS_UUID = 'pinned-dock@theshell';

const WINDOWS_IFACE = `
<node>
  <interface name="org.theshell.Windows1">
    <method name="Activate">
      <arg type="u" direction="in" name="id"/>
      <arg type="u" direction="in" name="timestamp"/>
    </method>
    <method name="Close">
      <arg type="u" direction="in" name="id"/>
    </method>
    <signal name="Changed"/>
    <signal name="FocusChanged"><arg type="u" name="id"/></signal>
  </interface>
</node>`;

import {
    INDICATOR_POSITIONS,
    INDICATOR_STYLES,
    makeIndicator,
    normalizeIndicators,
} from '../../indicators.js';
import { appIcon, appInfoMonitor, desktopAppInfo } from '../../appinfo.js';
import { idKey, makeRefresher, planKeyed, taskbarEntries } from '../../winlist.js';
import { touchedNames } from '../../filewatch.js';
import { attachMagnify, installMagnifyCss, magnifiedPixelSize, refreshMagnify, setMagnifyEdge } from '../../magnify.js';

const CORE_IFACE = `
<node>
  <interface name="org.theshell.Core1">
    <signal name="Ready"/>
  </interface>
</node>`;

export function enable(ctx) {
    const { Gtk, Gdk, Gio, GLib } = ctx;

    // The accent underline for the focused window's icon. Guarded on the DISPLAY
    // object, not module state: a hot reload imports a fresh module (cache-busted
    // URL), so a module-level flag would re-add one provider per reload forever.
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
                '.taskbar-active-v { border-left: 2px solid rgba(80,110,255,0.95); }' +
                // Keyboard focus after a click left a bright theme background
                // parked on the icon (read as a broken "selected" look).
                '.taskbar-item:focus { background: transparent; outline: none; }'
        );
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    const box = new Gtk.Box({ spacing: 2 });
    // `magnify: true` (per placement): the hovered icon grows, see magnify.js.
    const magnify = ctx.settings?.magnify === true;
    if (magnify) installMagnifyCss({ Gtk, Gdk });
    let wins = []; // last Windows1 snapshot
    let rendered = []; // wins in on-screen order (reverse flips it) — hit tests index this

    const settingsPath = GLib.build_filenamev([ctx.dataDir, 'settings.json']);

    // Dock-wide layout settings. `reverse` flips flow along the bar's axis: bottom-up
    // on a vertical bar, right-to-left on a horizontal one. NOTE: dataDir is per
    // extension, not per bar — two taskbars on different bars share the flag.
    let settings = { reverse: false, group: false, indicators: normalizeIndicators(ctx.settings?.indicators) };
    try {
        const [ok, bytes] = GLib.file_get_contents(settingsPath);
        const parsed = ok ? JSON.parse(new TextDecoder().decode(bytes)) : null;
        settings = {
            reverse: parsed?.reverse === true,
            group: parsed?.group === true,
            indicators: normalizeIndicators(parsed?.indicators ?? ctx.settings?.indicators),
        };
    } catch (e) {
        // missing/corrupt -> defaults
    }
    const writeSettings = () => {
        try {
            GLib.file_set_contents(settingsPath, `${JSON.stringify(settings, null, 2)}\n`);
        } catch (e) {
            ctx.logError(e, 'taskbar: could not write settings.json');
        }
    };

    const vertical = () => ctx.barEdge === 'left' || ctx.barEdge === 'right';

    // Icon squares scale with the bar: nearly as wide as the bar itself (3px breathing
    // room each side), so a dock gets big Ubuntu-style icons at NORMAL widths — the
    // square, the glyph and the button chrome must not each take their own bite, or a
    // 48px bar ends up with ~30px artwork. size:0 (natural thickness) falls back to a
    // comfortable dock default.
    const iconSide = () => Math.max(20, (ctx.barSize > 0 ? ctx.barSize : 48) - 6);

    // The flag is shared across instances (same dataDir); watch the file so a flip
    // made on another bar's taskbar applies here too. render is assigned below —
    // the monitor only fires from the main loop, never during this setup.
    try {
        const monitor = Gio.File.new_for_path(ctx.dataDir).monitor_directory(
            Gio.FileMonitorFlags.WATCH_MOVES,
            null
        );
        let debounce = 0;
        ctx.connect(monitor, 'changed', (_m, f, other, event) => {
            // GLib.file_set_contents lands as a temp file renamed onto
            // settings.json; touchedNames matches that too.
            if (!touchedNames(['settings.json'], f, other, event).length) return;
            if (debounce) ctx.timeoutRemove(debounce);
            debounce = ctx.timeoutAdd(150, () => {
                debounce = 0;
                const before = JSON.stringify(settings);
                try {
                    const [ok, bytes] = GLib.file_get_contents(settingsPath);
                    const parsed = ok ? JSON.parse(new TextDecoder().decode(bytes)) : null;
                    settings = {
                        reverse: parsed?.reverse === true,
                        group: parsed?.group === true,
                        indicators: normalizeIndicators(parsed?.indicators ?? ctx.settings?.indicators),
                    };
                } catch (e) {
                    settings = { reverse: false, group: false, indicators: normalizeIndicators(ctx.settings?.indicators) };
                }
                // Our own writeSettings comes back here. It already rebuilt.
                if (JSON.stringify(settings) !== before) rebuild();
                return GLib.SOURCE_REMOVE;
            });
        });
        ctx.onCleanup(() => monitor.cancel());
    } catch (e) {
        ctx.logError(e, 'taskbar: could not watch settings.json (direction flips need a reload)');
    }

    const WindowsProxy = Gio.DBusProxy.makeProxyWrapper(WINDOWS_IFACE);
    const proxy = WindowsProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Windows');
    const CoreProxy = Gio.DBusProxy.makeProxyWrapper(CORE_IFACE);
    const core = CoreProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Core');

    // idKey (winlist.js) mirrors the pinned-dock's fuzzy app-id match.
    const pinsDir = GLib.build_filenamev([GLib.get_user_state_dir(), 'theshell', 'bar', PINS_UUID]);
    const pinsPath = GLib.build_filenamev([pinsDir, 'pins.json']);
    let pinnedIds = new Set();
    const readPinned = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(pinsPath);
            const pins = ok ? JSON.parse(new TextDecoder().decode(bytes)) : [];
            pinnedIds = new Set(
                (Array.isArray(pins) ? pins : [])
                    .filter((p) => p && p.kind === 'app' && typeof p.app === 'string')
                    .map((p) => idKey(p.app))
            );
        } catch (e) {
            pinnedIds = new Set();
        }
    };
    const dockActive = () => !!(ctx.extensionEnabled && ctx.extensionEnabled(PINS_UUID));
    readPinned();
    try {
        GLib.mkdir_with_parents(pinsDir, 0o755);
        const pinsMonitor = Gio.File.new_for_path(pinsDir).monitor_directory(
            Gio.FileMonitorFlags.WATCH_MOVES, null);
        // Debounced like the settings watcher: a file created in place (an editor,
        // `echo >`) arrives as CREATED and then CHANGES_DONE_HINT.
        let pinsDebounce = 0;
        ctx.connect(pinsMonitor, 'changed', (_m, file, other, event) => {
            // The taskbar's own writePins and the dock both write pins.json as a
            // temp file renamed onto it, so the name is in `other`, not `file`.
            if (!touchedNames(['pins.json'], file, other, event).length) return;
            if (pinsDebounce) ctx.timeoutRemove(pinsDebounce);
            pinsDebounce = ctx.timeoutAdd(150, () => {
                pinsDebounce = 0;
                const before = [...pinnedIds].sort().join('\n');
                readPinned();
                // "Pin <app>" reaches the screen only through here. A reorder in the
                // dock rewrites the file without changing the pinned set.
                if ([...pinnedIds].sort().join('\n') !== before) render();
                return GLib.SOURCE_REMOVE;
            });
        });
        // Cancel on teardown or every hot reload leaks an inotify watch (Kimi).
        if (ctx.onCleanup) ctx.onCleanup(() => pinsMonitor.cancel());
    } catch (e) {
        ctx.logError(e, 'taskbar: could not watch pins.json (pin filtering needs a reload)');
    }

    // One button per entry, kept across window-list updates and keyed by the
    // entry's key (the window id, or the app when grouped). A title change updates
    // a tooltip; it does not rebuild the row. key -> { btn, img, indicator, entry,
    // appId, tooltip, minimised, mark }.
    const buttons = new Map();
    let shownKeys = []; // the keys of `rendered`, in on-screen order
    let builtFor = '';

    const indicatorState = (rec) => ({
        running: true,
        focused: !!rec.entry.focused,
        count: rec.entry.wins.length,
        position: settings.indicators.position,
        styleFocused: settings.indicators.focused,
        styleRunning: settings.indicators.running,
    });

    const makeButton = (entry) => {
        const rec = { entry, appId: null, tooltip: null, minimised: null, mark: '' };
        const btn = new Gtk.Button();
        btn.add_css_class('flat');
        btn.add_css_class('taskbar-item');
        // Stay square: the slot box stretches children across the bar's thickness,
        // which turns icons into wide rows on a thick dock.
        btn.set_halign(Gtk.Align.CENTER);
        btn.set_valign(Gtk.Align.CENTER);
        const side = iconSide();
        const img = new Gtk.Image();
        img.set_pixel_size(magnify ? magnifiedPixelSize(side) : Math.max(16, side - 6)); // 16 = icon-theme floor
        btn.set_size_request(side, side);
        if (magnify) attachMagnify(Gtk, box, btn, img);
        // Dash-to-Dock style indicator: position + per-state style from
        // settings, drawn over the button, never intercepting clicks.
        const overlay = new Gtk.Overlay();
        overlay.set_child(img);
        const indicator = makeIndicator({ Gtk, GLib }, () => indicatorState(rec));
        overlay.add_overlay(indicator);
        btn.set_child(overlay);
        btn.connect('clicked', () => {
            const w = rec.entry;
            // Grouped: focus the group; repeat clicks cycle its windows.
            // A visible member first: in a mixed group the snapshot may list a
            // minimised window before a shown one, and a click should not pull
            // the hidden one back (CodeRabbit). A fully minimised group restores.
            let target = w.wins.find((x) => !x.minimized) || w.wins[0];
            if (w.wins.length > 1 && w.focused) {
                const cur = w.wins.findIndex((x) => x.focused);
                target = w.wins[(cur + 1) % w.wins.length];
            }
            proxy.ActivateRemote(target.id, 0, (_r, err) => {
                if (err) ctx.logError(err, 'taskbar: Activate failed');
            });
        });
        Object.assign(rec, { btn, img, indicator });
        return rec;
    };

    // Bring one button up to date with its entry, touching only what changed.
    const updateButton = (rec, w) => {
        rec.entry = w;
        if (rec.appId !== w.app_id) {
            rec.appId = w.app_id;
            rec.img.set_from_gicon(appIcon(w.app_id));
        }
        // Every window of the group minimised: the icon stays, dimmed, and a click
        // restores it (Activate on a minimised window is how it comes back).
        const allMinimised = w.wins.length > 0 && w.wins.every((x) => x.minimized);
        if (rec.minimised !== allMinimised) {
            rec.minimised = allMinimised;
            rec.btn.set_opacity(allMinimised ? 0.45 : 1);
            if (allMinimised) rec.btn.add_css_class('taskbar-minimized');
            else rec.btn.remove_css_class('taskbar-minimized');
        }
        const tooltip = w.wins.length > 1
            ? w.wins.map((x) => x.title || x.app_id).join('\n')
            : w.title || w.app_id || `window ${w.id}`;
        if (rec.tooltip !== tooltip) {
            rec.tooltip = tooltip;
            rec.btn.set_tooltip_text(tooltip);
        }
        const mark = `${!!w.focused}/${w.wins.length}`;
        if (rec.mark !== mark) {
            rec.mark = mark;
            rec.indicator.queue_draw();
        }
    };

    // Drop every button; the next render builds them fresh. For changes that touch
    // all of them at once: icon size, bar edge, indicator styles, grouping.
    const rebuild = () => {
        builtFor = '';
        render();
    };

    const render = () => {
        const vert = vertical();
        const shape = `${vert}/${iconSide()}/${settings.group}`;
        if (shape !== builtFor) {
            for (const rec of buttons.values()) box.remove(rec.btn);
            buttons.clear();
            shownKeys = [];
            builtFor = shape;
            box.set_orientation(vert ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL);
            box._magHover = null;
            if (magnify) setMagnifyEdge(box, ctx.barEdge);
        }
        // Only windows of UNPINNED apps get taskbar entries while the pinned
        // dock is present — its pins carry the indicator for the rest.
        rendered = taskbarEntries(wins, {
            group: settings.group,
            reverse: settings.reverse,
            pinned: dockActive() ? pinnedIds : null,
        });
        const keys = rendered.map((e) => e.key);
        const plan = planKeyed(shownKeys, keys);
        shownKeys = keys;
        for (const key of plan.remove) {
            box.remove(buttons.get(key).btn);
            buttons.delete(key);
        }
        for (const w of rendered) {
            let rec = buttons.get(w.key);
            if (!rec) {
                rec = makeButton(w);
                buttons.set(w.key, rec);
                box.append(rec.btn);
            }
            updateButton(rec, w);
        }
        if (plan.reordered) {
            // On-screen order must match `rendered`: the context-menu hit test
            // indexes it by child position.
            let prev = null;
            for (const w of rendered) {
                const btn = buttons.get(w.key).btn;
                if (btn.get_prev_sibling() !== prev) box.reorder_child_after(btn, prev);
                prev = btn;
            }
        }
        // An icon added, removed or moved changes the hovered one's neighbours.
        // Renders follow window-list changes, never pointer motion.
        if (magnify) refreshMagnify(box);
    };

    // The Windows property is served non-cached (EmitsChangedSignal=false), so read it
    // through Properties.Get on every Changed — never through the proxy's stale cache.
    // A focus change sends both FocusChanged and Changed, and a busy window sends
    // Changed several times a second: the refresher reads once per main-loop turn
    // and never runs two reads at once.
    let lastList = '';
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
            null,
            Gio.DBusCallFlags.NONE,
            -1,
            null,
            (conn, res) => {
                try {
                    // Torn down while the read was out: no widgets to update.
                    if (disposed) return;
                    let next;
                    try {
                        const [value] = conn.call_finish(res).deepUnpack();
                        const list = value.deepUnpack();
                        next = list.map((entry) => {
                            const get = (k) => (entry[k] !== undefined ? entry[k].deepUnpack() : undefined);
                            return {
                                id: get('id'),
                                title: get('title') || '',
                                app_id: get('app_id') || '',
                                workspace: get('workspace'),
                                focused: get('focused') === true,
                                // 0 on an older Core; execForPid handles that.
                                pid: get('pid') || 0,
                                // Absent on an older Core. `minimized` = hidden by the
                                // user; Activate brings it back.
                                minimized: (get('states') || []).includes('minimized'),
                            };
                        });
                    } catch (e) {
                        // Windows1 absent (older Core / bus down): empty taskbar, no noise.
                        next = [];
                    }
                    // Geometry-only changes (a window being dragged) leave every
                    // field above alone: nothing to redraw.
                    const sig = JSON.stringify(next);
                    if (sig !== lastList) {
                        lastList = sig;
                        wins = next;
                        render();
                    }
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

    readWindows();
    ctx.subscribeSignal(proxy, 'Changed', () => readWindows());
    ctx.subscribeSignal(proxy, 'FocusChanged', () => readWindows());
    ctx.subscribeSignal(core, 'Ready', () => readWindows()); // Core (re)started

    // --- pin support (shared pins.json in the pinned dock's dataDir) -----------------

    /// Write the pin list as a temp file renamed over pins.json, so a reader never
    /// sees half-written JSON. The dock reads truncated JSON as "no pins" and would
    /// show an empty dock. The rename reaches the dock's monitor as one RENAMED
    /// event with pins.json as the new name (see filewatch.js).
    ///
    /// This does NOT make the file safe against two writers. The dock keeps its own
    /// in-memory list and writes it whole, so a reorder there can still land on top of
    /// a pin added here. Fixing that properly needs one owner for the file rather than
    /// two extensions editing it in parallel.
    const writePins = (list) => {
        const tmp = `${pinsPath}.tmp-${Date.now()}`;
        try {
            GLib.mkdir_with_parents(pinsDir, 0o755);
            if (!GLib.file_set_contents(tmp, `${JSON.stringify(list, null, 2)}\n`)) return;
            if (GLib.rename(tmp, pinsPath) !== 0) GLib.unlink(tmp);
        } catch (e) {
            ctx.logError(e, 'taskbar: could not write pins.json');
            try { GLib.unlink(tmp); } catch (e2) { /* nothing to clean up */ }
        }
    };


    // How to relaunch an app that has NO .desktop entry, resolved from the running
    // process: an AppImage exports APPIMAGE=<the .AppImage path> (its /proc exe
    // points into a temporary mount that will not exist next time), otherwise the
    // executable itself. Returns null when nothing usable is found.
    const execForPid = (pid) => {
        if (!pid) return null;
        try {
            const [ok, bytes] = GLib.file_get_contents(`/proc/${pid}/environ`);
            if (ok) {
                for (const entry of new TextDecoder().decode(bytes).split('\0')) {
                    if (entry.startsWith('APPIMAGE=')) {
                        const p = entry.slice('APPIMAGE='.length);
                        if (p && GLib.file_test(p, GLib.FileTest.IS_EXECUTABLE)) return p;
                    }
                }
            }
        } catch (e) { /* short-lived process, or a hardened /proc: fall through */ }
        try {
            const exe = GLib.file_read_link(`/proc/${pid}/exe`);
            // "(deleted)" suffixes and temp-mount paths are useless next session.
            if (exe && !exe.endsWith(' (deleted)') && GLib.file_test(exe, GLib.FileTest.IS_EXECUTABLE)) {
                return exe;
            }
        } catch (e) { /* not readable */ }
        return null;
    };

    const pinApp = (appId, exec) => {
        let pins = [];
        try {
            const [ok, bytes] = GLib.file_get_contents(pinsPath);
            if (ok) pins = JSON.parse(new TextDecoder().decode(bytes));
        } catch (e) {
            // missing/invalid → start fresh
        }
        if (!Array.isArray(pins)) pins = [];
        if (pins.some((p) => p && p.kind === 'app' && p.app === appId)) return;
        const entry = { kind: 'app', app: appId };
        // Only for apps the desktop database can't launch on its own.
        if (exec && !desktopAppInfo(appId, { fresh: true })) entry.exec = exec;
        pins.push(entry);
        writePins(pins);
    };

    // Which window icon sits at the click (extension-local coords from the bar's
    // context-menu router), along the bar's MAIN axis — indexed into `rendered`,
    // the on-screen order.
    const windowAt = (x, y) => {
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

    // Icons re-stack when the bar moves to/from a side edge.
    ctx.onBarChanged(() => rebuild());

    // An app installed, removed or edited: its .desktop icon may have changed.
    // Buttons only reload an icon when their app id changes, so forget the ones
    // shown and redraw. Installs come in bursts: one redraw per burst.
    const apps = appInfoMonitor();
    if (apps) {
        let pending = 0;
        ctx.connect(apps, 'changed', () => {
            if (pending) return;
            pending = ctx.timeoutAdd(250, () => {
                pending = 0;
                for (const rec of buttons.values()) rec.appId = null;
                render();
                return GLib.SOURCE_REMOVE;
            });
        });
    }

    const cycle = (list, cur) => list[(list.indexOf(cur) + 1) % list.length];
    const indicatorEntries = () => [
        {
            label: `Indicators: ${settings.indicators.position}`,
            activate: () => {
                settings.indicators.position = cycle(INDICATOR_POSITIONS, settings.indicators.position);
                writeSettings();
                rebuild();
            },
        },
        {
            label: `Focused style: ${settings.indicators.focused}`,
            activate: () => {
                settings.indicators.focused = cycle(INDICATOR_STYLES, settings.indicators.focused);
                writeSettings();
                rebuild();
            },
        },
        {
            label: `Running style: ${settings.indicators.running}`,
            activate: () => {
                settings.indicators.running = cycle(INDICATOR_STYLES, settings.indicators.running);
                writeSettings();
                rebuild();
            },
        },
    ];

    const directionEntry = () => ({
        label: settings.reverse ? 'Direction: normal' : 'Direction: reverse',
        activate: () => {
            settings.reverse = !settings.reverse;
            writeSettings();
            render();
        },
    });
    const groupEntry = () => ({
        label: settings.group ? 'Group windows: on' : 'Group windows: off',
        activate: () => {
            settings.group = !settings.group;
            writeSettings();
            render();
        },
    });

    return {
        widget: box,
        contextMenu: (x, y) => {
            const w = windowAt(typeof x === 'number' ? x : -1, typeof y === 'number' ? y : -1);
            if (!w) return [directionEntry(), groupEntry(), ...indicatorEntries()];
            // ICON menus are APP menus only (GNOME dash shape): New Window, pin
            // toggle, details, quit. The taskbar's own knobs live on the
            // empty-area menu above — mixing them here buried "keep in dock"
            // in a wall of settings (user report).
            const entries = [];
            if (w.app_id && ctx.extensionEnabled && ctx.extensionEnabled(PINS_UUID)) {
                // Human name over raw reverse-DNS app_id where a .desktop provides one.
                const info = desktopAppInfo(w.app_id);
                const name = (info && info.get_display_name()) || w.app_id;
                entries.push({
                    // The id is what survives a re-render while this menu is open. The
                    // label alone nearly does — "Pin Firefox" names its app — but only
                    // where a .desktop supplies a display name; without one it falls back
                    // to the app_id, and two windows of the same unnamed app produce the
                    // same string. The id is the app, always (see inbar.js).
                    id: `pin:${idKey(w.app_id)}`,
                    label: `Pin ${name}`,
                    activate: () => pinApp(w.app_id, execForPid(w.pid ?? (w.wins && w.wins[0] && w.wins[0].pid))),
                });
            }
            if (w.app_id) {
                const info = desktopAppInfo(w.app_id);
                if (info) {
                    entries.push({
                        label: 'New Window',
                        activate: () => {
                            // On the Core, in app.slice — see ctx.launchApp.
                            try { ctx.launchApp(info); } catch (e) {
                                ctx.logError(e, 'taskbar: New Window failed');
                            }
                        },
                    });
                }
                // App Info: the software center's detail page (works for Flatpaks
                // and repo apps alike). Only offered when a store exists to open it.
                const store = ['gnome-software', 'bazaar'].find(
                    (bin) => GLib.find_program_in_path(bin) !== null);
                if (store) {
                    entries.push({
                        label: 'App Info',
                        activate: () => {
                            try {
                                const argv = store === 'gnome-software'
                                    ? ['gnome-software', `--details=${w.app_id}`]
                                    : ['bazaar', 'window', '--auto-service', `--appstream=${w.app_id}`];
                                ctx.spawnDetached(argv, 'taskbar: App Info');
                            } catch (e) {
                                ctx.logError(e, 'taskbar: App Info failed');
                            }
                        },
                    });
                }
            }
            const group = w.wins && w.wins.length > 1 ? w.wins : [w];
            entries.push({
                label: group.length > 1
                    ? `Quit ${w.app_id || 'app'} (${group.length} windows)`
                    : `Close “${(w.title || w.app_id || 'window').slice(0, 28)}”`,
                activate: () => {
                    for (const g of group) {
                        proxy.CloseRemote(g.id, (_r, err) => {
                            if (err) ctx.logError(err, 'taskbar: Close failed');
                        });
                    }
                },
            });
            return entries;
        },
    };
}

export function disable() {
    // All timers/signals were ctx-tracked; nothing else to free.
}
