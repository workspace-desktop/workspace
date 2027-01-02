// Taskbar — the SHELL's running windows (org.workspacedesktop.Windows1), one square icon per
// window: tooltip shows the title, click focuses it (the Core switches workspaces
// first when it lives elsewhere), the active window carries an accent underline.
// With the setting `titles`, a button per window with its name instead.
// Right-click an icon (routed through the bar's item context menu): pin its app to
// the pinned dock (entry hidden when that extension isn't on the bar), put a single
// window full screen, or close it.
//
// Windows1 may be absent (older Core, bus down): the taskbar renders nothing and
// retries on the Core's Ready signal — never an error the user has to care about.

// Pins are SHARED state with pinned-dock@workspace: one JSON file in that extension's
// dataDir (both sides hardcode the uuid, which is the stable contract). This side only
// APPENDS app pins; the dock owns rendering/unpinning and watches the file.
const PINS_UUID = 'pinned-dock@workspace';

const WINDOWS_IFACE = `
<node>
  <interface name="org.workspacedesktop.Windows1">
    <method name="Activate">
      <arg type="u" direction="in" name="id"/>
      <arg type="u" direction="in" name="timestamp"/>
    </method>
    <method name="Close">
      <arg type="u" direction="in" name="id"/>
    </method>
    <method name="SetState">
      <arg type="u" direction="in" name="id"/>
      <arg type="s" direction="in" name="state"/>
      <arg type="b" direction="in" name="value"/>
    </method>
    <signal name="Changed"/>
    <signal name="FocusChanged"><arg type="u" name="id"/></signal>
  </interface>
</node>`;

import {
    INDICATOR_POSITIONS,
    INDICATOR_STYLES,
    dockIconSide,
    dockItemAt,
    installDockCss,
    makeIndicator,
    normalizeIndicators,
    sizeDockButton,
    validIndicators,
} from '../../indicators.js';
import { appIcon, desktopAppInfo, onAppsChanged, pinAppInfo, pinAppKey, windowAppInfo, windowKeys } from '../../appinfo.js';
import { focusedIn, fullScreenEntry, idKey, inTaskbar, makeRefresher, planKeyed, taskbarClick, taskbarEntries } from '../../winlist.js';
import { touchedNames } from '../../filewatch.js';
import { attachMagnify, dockIconSize, installMagnifyCss, magnifyFit, refreshMagnify, setMagnifyEdge } from '../../magnify.js';
import { MAX_DROP, addPins, pinForPath, readPins } from '../../pins.js';
import { wrapTip } from '../../../workspace-theme/tooltip.js';
import { windowList } from '../../window-list.js';

const CORE_IFACE = `
<node>
  <interface name="org.workspacedesktop.Core1">
    <signal name="Ready"/>
  </interface>
</node>`;

// How wide a button with a name wants to be, in characters: about 160 px with its icon.
const NAME_CHARS = 16;
// Below this many px inside such a button there is room for the icon only, in the middle.
// With less than about 45 px beside the icon, a name is only a letter or two.
const MIN_NAMED = 72;

// These three find their widgets through the one that calls. A closure over the button
// would keep it alive after its window closed, see onMagnifyEnter in magnify.js.
const rememberFocus = (press) => {
    const rec = press.get_widget()?._rec;
    if (rec) rec.pressed = { focused: focusedIn(rec.entry) };
};
// After the click of this press, if there is one. A press that ends beside the button is no
// click, and the next click without a pointer must not go by the focus from back then.
const forgetFocus = (ctx) => (press) => {
    const rec = press.get_widget()?._rec;
    const pressed = rec?.pressed;
    if (pressed) ctx.timeoutAdd(0, () => {
        if (rec.pressed === pressed) rec.pressed = null;
        return ctx.GLib.SOURCE_REMOVE;
    });
};
const showName = (ctx) => (room, width) => {
    const row = room.get_prev_sibling();
    const fits = width >= MIN_NAMED;
    if (!row || row.get_last_child().visible === fits) return;
    // After the layout that reports the width, not during it.
    ctx.timeoutAdd(0, () => {
        row.get_last_child().visible = fits;
        row.get_first_child().hexpand = !fits;
        return ctx.GLib.SOURCE_REMOVE;
    });
};

export function enable(ctx) {
    const { Gtk, Gdk, Gio, GLib } = ctx;

    installDockCss({ Gtk, Gdk });

    const box = new Gtk.Box({ spacing: 2 });
    // `magnify: true` (per placement): the hovered icon grows, see magnify.js.
    const magnify = ctx.settings?.magnify === true;
    if (magnify) installMagnifyCss({ Gtk, Gdk });
    // `titles: true` (per placement): one button per window, with its name. Only a bar
    // along the whole top or bottom edge has a fixed length to share out.
    const named = () => ctx.settings?.titles === true && ctx.barFill === true && !vertical();
    let wins = []; // last Windows1 snapshot
    let rendered = []; // wins in on-screen order (reverse flips it) — hit tests index this

    const settingsPath = GLib.build_filenamev([ctx.dataDir, 'settings.json']);

    // `picked` and `group` are what the user chose in the menu. Only that is saved,
    // so the bar's own setting and a new shell profile still count for the rest.
    let settings;
    const placed = normalizeIndicators(ctx.settings?.indicators);
    const readSettings = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(settingsPath);
            const parsed = ok ? JSON.parse(new TextDecoder().decode(bytes)) : null;
            const picked = validIndicators(parsed?.indicators);
            settings = {
                reverse: parsed?.reverse === true,
                group: typeof parsed?.group === 'boolean' ? parsed.group : undefined,
                picked,
                indicators: { ...placed, ...picked },
            };
        } catch (e) {
            settings = { reverse: false, group: undefined, picked: {}, indicators: { ...placed } };
        }
    };
    readSettings();
    const writeSettings = () => {
        try {
            const { reverse, group, picked } = settings;
            GLib.file_set_contents(settingsPath, `${JSON.stringify({ reverse, group, indicators: picked }, null, 2)}\n`);
        } catch (e) {
            ctx.logError(e, 'taskbar: could not write settings.json');
        }
    };

    const vertical = () => ctx.barEdge === 'left' || ctx.barEdge === 'right';
    const iconSide = () => dockIconSide(ctx);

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
                readSettings();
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
    const proxy = WindowsProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Windows');
    const CoreProxy = Gio.DBusProxy.makeProxyWrapper(CORE_IFACE);
    const core = CoreProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Core');

    const pinsDir = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'bar', PINS_UUID]);
    const pinsPath = GLib.build_filenamev([pinsDir, 'pins.json']);
    let pinnedApps = [];
    // Through pins.js, which reads only a regular file of bounded size: a FIFO
    // put in place of pins.json would otherwise block the bar.
    const readPinned = () => {
        pinnedApps = readPins(pinsPath).filter((p) => p.kind === 'app');
    };
    const dockActive = () => !!(ctx.extensionEnabled && ctx.extensionEnabled(PINS_UUID));
    // Beside the pinned apps, which show one icon each, the other apps do too.
    const grouped = () => settings.group ?? (dockActive() && !named());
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
                const apps = () => pinnedApps.map((p) => JSON.stringify(p)).sort().join('\n');
                const before = apps();
                readPinned();
                // "Pin <app>" reaches the screen only through here. A reorder in the
                // dock rewrites the file without changing the pinned set.
                if (apps() !== before) render();
                return GLib.SOURCE_REMOVE;
            });
        });
        // Cancel on teardown or every hot reload leaks an inotify watch.
        if (ctx.onCleanup) ctx.onCleanup(() => pinsMonitor.cancel());
    } catch (e) {
        ctx.logError(e, 'taskbar: could not watch pins.json (pin filtering needs a reload)');
    }

    // One button per entry, kept across window-list updates and keyed by the
    // entry's key (the window id, or the app when grouped). A title change updates
    // a tooltip and the name; it does not rebuild the row. key -> { btn, img, label,
    // indicator, entry, appId, tooltip, name, minimised, focused, mark, pressed }.
    // `label` is there with `titles`, `indicator` without.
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
        const rec = { entry, appId: null, shown: null, titles: null, list: null, name: null, minimised: null, focused: false, mark: '', pressed: null };
        const btn = new Gtk.Button();
        btn.add_css_class('flat');
        btn.add_css_class('taskbar-item');
        const side = sizeDockButton({ Gtk }, btn, ctx);
        const img = new Gtk.Image();
        rec.btn = btn;
        rec.img = img;
        btn.connect('query-tooltip', (_btn, _x, _y, _keyboard, tip) => {
            if (!rec.titles) return false; // one window: the button's own text
            // Made when it is first shown: titles can change many times a second.
            rec.list ??= windowList(Gtk, rec.titles);
            tip.set_custom(rec.list);
            return true;
        });
        if (named()) {
            fillNamed(rec, side);
            return rec;
        }
        img.set_pixel_size(dockIconSize(side, magnify));
        // A bar too thin to fit a grown icon gets plain ones.
        if (magnify && magnifyFit(side)) attachMagnify(Gtk, box, btn, img);
        // Dash-to-Dock style indicator: position + per-state style from
        // settings, drawn over the button, never intercepting clicks.
        const overlay = new Gtk.Overlay();
        overlay.set_child(img);
        const indicator = makeIndicator({ Gtk, GLib }, () => indicatorState(rec));
        overlay.add_overlay(indicator);
        btn.set_child(overlay);
        btn.connect('clicked', () => activate(taskbarClick(rec.entry).id));
        rec.indicator = indicator;
        return rec;
    };

    const activate = (id) => proxy.ActivateRemote(id, 0, (_r, err) => {
        if (err) ctx.logError(err, 'taskbar: Activate failed');
    });

    // The inside of a button with the window's name. Every button asks for the same
    // width, whatever its name is, and gives way when the bar is full.
    const fillNamed = (rec, side) => {
        const { btn, img } = rec;
        btn._rec = rec;
        btn.add_css_class('taskbar-named');
        btn.set_halign(Gtk.Align.FILL);
        img.set_pixel_size(Math.min(20, dockIconSize(side)));
        const overlay = new Gtk.Overlay({ overflow: Gtk.Overflow.HIDDEN });
        // Never seen. A label is the one widget with a wide natural width and a small
        // minimum, and its text never changes, so a new name moves nothing.
        overlay.set_child(new Gtk.Label({
            label: '0'.repeat(40), opacity: 0, max_width_chars: NAME_CHARS,
            ellipsize: 3, accessible_role: Gtk.AccessibleRole.PRESENTATION,
        }));
        const row = new Gtk.Box({ spacing: 6 });
        rec.label = new Gtk.Label({ xalign: 0, hexpand: true, ellipsize: 3 });
        row.append(img);
        row.append(rec.label);
        overlay.add_overlay(row);
        // Reports the width, see showName.
        const room = new Gtk.DrawingArea({ can_target: false });
        room.connect('resize', showName(ctx));
        overlay.add_overlay(room);
        btn.set_child(overlay);
        // The press can take the focus from the window before the click arrives.
        const press = new Gtk.GestureClick({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
        press.connect('pressed', rememberFocus);
        press.connect('end', forgetFocus(ctx));
        btn.add_controller(press);
        btn.connect('clicked', () => {
            const { id, minimize } = taskbarClick(rec.entry, { focused: rec.pressed?.focused, minimize: true });
            if (!minimize) activate(id);
            else proxy.SetStateRemote(id, 'minimized', true, (_r, err) => {
                if (err) ctx.logError(err, 'taskbar: SetState failed');
            });
        });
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
            // A name stays readable, so only its icon fades.
            (rec.label ? rec.img : rec.btn).set_opacity(allMinimised ? 0.45 : 1);
            if (allMinimised) rec.btn.add_css_class('taskbar-minimized');
            else rec.btn.remove_css_class('taskbar-minimized');
        }
        const titles = w.wins.length > 1 ? w.wins.map((x) => x.title || x.app_id) : null;
        const tooltip = titles?.join('\n') ?? (w.title || w.app_id || `window ${w.id}`);
        // A title can hold a line break itself, so the text alone doesn't tell the windows apart.
        const shown = titles?.join('\0') ?? tooltip;
        if (rec.shown !== shown) {
            rec.shown = shown;
            rec.titles = titles;
            rec.list = null;
            rec.btn.set_tooltip_text(wrapTip(tooltip));
        }
        if (rec.label) {
            const app = () => windowAppInfo(w.app_id)?.get_display_name() || w.app_id;
            const name = w.wins.length > 1 ? `${app()} (${w.wins.length})` : tooltip.replace(/\s+/g, ' ');
            if (rec.name !== name) {
                rec.name = name;
                rec.label.set_text(name);
                rec.btn.update_property([Gtk.AccessibleProperty.LABEL], [name]);
            }
            if (rec.focused !== !!w.focused) {
                rec.focused = !!w.focused;
                if (rec.focused) rec.btn.add_css_class('taskbar-focused');
                else rec.btn.remove_css_class('taskbar-focused');
            }
            return;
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
        const shape = `${vert}/${iconSide()}/${grouped()}/${named()}`;
        if (shape !== builtFor) {
            for (const rec of buttons.values()) box.remove(rec.btn);
            buttons.clear();
            shownKeys = [];
            builtFor = shape;
            box.set_orientation(vert ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL);
            box._magHover = null;
            if (magnify) setMagnifyEdge(box, ctx.barEdge, iconSide());
        }
        // Only windows of UNPINNED apps get taskbar entries while the pinned
        // dock is present — its pins carry the indicator for the rest. With names,
        // every window has its button.
        rendered = taskbarEntries(wins, {
            group: grouped(),
            reverse: settings.reverse,
            pinned: dockActive() && !named() ? new Set(pinnedApps.map(pinAppKey)) : null,
            key: windowKeys(pinnedApps),
        });
        const keys = rendered.map((e) => e.key);
        const plan = planKeyed(shownKeys, keys);
        const hadItems = shownKeys.length;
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
        if (plan.remove.length || shownKeys.length !== hadItems) ctx.itemsChanged?.();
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
            'org.workspacedesktop.Core',
            '/org/workspacedesktop/Windows',
            'org.freedesktop.DBus.Properties',
            'Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Windows1', 'Windows']),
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
                        next = list.flatMap((entry) => {
                            const get = (k) => (entry[k] !== undefined ? entry[k].deepUnpack() : undefined);
                            // Absent on an older Core.
                            const states = get('states') || [];
                            if (!inTaskbar(states)) return [];
                            return [{
                                id: get('id'),
                                title: get('title') || '',
                                app_id: get('app_id') || '',
                                workspace: get('workspace'),
                                focused: get('focused') === true,
                                // 0 on an older Core; execForPid handles that.
                                pid: get('pid') || 0,
                                // `minimized` = hidden by the user; Activate brings it back.
                                minimized: states.includes('minimized'),
                                // For the icon menu's Full screen entry.
                                fullscreen: states.includes('fullscreen'),
                            }];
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

    // Pins are added through pins.js, which reads pins.json, adds and writes it
    // back the way the dock and the desktop icons do. GLib writes a temp file and
    // renames it over pins.json, which the dock's monitor sees as one RENAMED event
    // (see filewatch.js).

    // How to relaunch an app that has NO .desktop entry, resolved from the running
    // process: an AppImage exports APPIMAGE=<the .AppImage path> (its /proc exe
    // points into a temporary mount that will not exist next time), otherwise the
    // executable itself. Returns null when nothing usable is found.
    // Only for a process in the bar's own mount namespace. A Flatpak or Snap app
    // has its own, and could otherwise set APPIMAGE (or run an ELF) it wrote in
    // its data folder; a pin of its button would then run that file outside the
    // sandbox. A namespace that can't be read counts as someone else's.
    const sameMountNs = (pid) => {
        try {
            return GLib.file_read_link(`/proc/${pid}/ns/mnt`) === GLib.file_read_link('/proc/self/ns/mnt');
        } catch (e) {
            return false;
        }
    };
    const execForPid = (pid) => {
        if (!pid || !sameMountNs(pid)) return null;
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

    // The program of a window for the name in its menu. Only the link: the file can be on a
    // drive that does not answer, and the menu must open anyway.
    const programLink = (pid) => {
        try {
            return sameMountNs(pid) ? GLib.file_read_link(`/proc/${pid}/exe`) : null;
        } catch (e) {
            return null; // gone, or not readable
        }
    };

    const pinFor = (appId, pid) => {
        const pin = { kind: 'app', app: appId };
        // Only for apps the desktop database can't launch on its own.
        const exec = desktopAppInfo(appId, { fresh: true }) ? null : execForPid(pid);
        return exec ? { ...pin, exec } : pin;
    };

    // Files and folders dropped on the taskbar go to the dock's pins, when a dock
    // is on a bar to show them. COPY only: pinning moves nothing, and a MOVE could
    // let the drag source delete what it thinks was moved.
    try {
        const drop = Gtk.DropTarget.new(Gdk.FileList.$gtype, Gdk.DragAction.COPY);
        drop.connect('drop', (_t, value) => {
            if (!dockActive()) return false;
            try {
                const files = (value?.get_files?.() ?? []).slice(0, MAX_DROP);
                addPins(pinsPath, files.map((f) => pinForPath(f.get_path())).filter(Boolean));
                return true;
            } catch (e) {
                ctx.logError(e, 'taskbar: could not pin the dropped files');
                return false;
            }
        });
        box.add_controller(drop);
    } catch (e) {
        ctx.logError(e, 'taskbar: no drop target');
    }

    const windowAt = (x, y) => dockItemAt(box, rendered, vertical(), x, y);

    // Icons re-stack when the bar moves to/from a side edge.
    ctx.onBarChanged(() => rebuild());

    // An app installed, removed or edited: its .desktop icon may have changed.
    // Buttons only reload an icon when their app id changes, so forget the ones
    // shown and redraw.
    onAppsChanged(ctx, () => {
        for (const rec of buttons.values()) rec.appId = null;
        render();
    });

    // Each indicator setting lists its values; the menu expands the list in place
    // with the current one checked.
    const shown = (v) => (typeof v === 'string' && v ? v[0].toUpperCase() + v.slice(1) : '');
    const choiceEntry = (label, values, key) => ({
        label,
        choices: values.map((v) => ({
            label: shown(v),
            selected: settings.indicators[key] === v,
            activate: () => {
                settings.picked[key] = v;
                settings.indicators[key] = v;
                writeSettings();
                rebuild();
            },
        })),
    });
    const indicatorEntries = () => [
        choiceEntry('Indicators', INDICATOR_POSITIONS, 'position'),
        choiceEntry('Focused style', INDICATOR_STYLES, 'focused'),
        choiceEntry('Running style', INDICATOR_STYLES, 'running'),
    ];

    const directionEntry = () => ({
        label: 'Reverse order',
        checked: !!settings.reverse,
        activate: () => {
            settings.reverse = !settings.reverse;
            writeSettings();
            render();
        },
    });
    const groupEntry = () => ({
        label: 'Group windows',
        checked: grouped(),
        activate: () => {
            settings.group = !grouped();
            writeSettings();
            render();
        },
    });

    return {
        widget: box,
        contextMenu: (x, y) => {
            const w = windowAt(typeof x === 'number' ? x : -1, typeof y === 'number' ? y : -1);
            if (!w) return [directionEntry(), groupEntry(), ...(named() && !dockActive() ? [] : indicatorEntries())];
            // ICON menus are APP menus only (GNOME dash shape): New Window, pin
            // toggle, details, quit. The taskbar's own knobs live on the
            // empty-area menu above — mixing them here buried "keep in dock"
            // in a wall of settings (user report).
            const entries = [];
            if (w.app_id && ctx.extensionEnabled && ctx.extensionEnabled(PINS_UUID)) {
                // Human name over raw reverse-DNS app_id where a .desktop provides one:
                // the name the pin will have.
                const pid = w.pid ?? w.wins?.[0]?.pid;
                const info = pinAppInfo({ app: w.app_id, get exec() { return programLink(pid); } });
                const name = info?.get_display_name() || w.app_id;
                entries.push({
                    // The id is what survives a re-render while this menu is open. The
                    // label alone nearly does — "Pin Firefox" names its app — but only
                    // where a .desktop supplies a display name; without one it falls back
                    // to the app_id, and two windows of the same unnamed app produce the
                    // same string. The id is the app, always (see inbar.js).
                    id: `pin:${idKey(w.app_id)}`,
                    label: `Pin ${name}`,
                    activate: () => addPins(pinsPath, [pinFor(w.app_id, pid)]),
                });
            }
            if (w.app_id) {
                const info = desktopAppInfo(w.app_id);
                if (info) {
                    entries.push({
                        label: 'New window',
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
                        label: 'App info',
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
            // One window: it can go full screen (the compositor's kind, the app
            // keeps its title bar). A grouped icon stands for several.
            if (group.length === 1) {
                const full = fullScreenEntry(w.fullscreen ? ['fullscreen'] : []);
                entries.push({
                    label: full.label,
                    activate: () => {
                        proxy.SetStateRemote(w.id, full.state, full.value, (_r, err) => {
                            if (err) ctx.logError(err, 'taskbar: SetState failed');
                        });
                    },
                });
            }
            entries.push({
                label: group.length > 1
                    ? `Quit ${w.app_id || 'app'} (${group.length} windows)`
                    : `Close "${(w.title || w.app_id || 'window').slice(0, 28)}"`,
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
