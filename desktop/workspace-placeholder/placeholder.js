#!/usr/bin/env -S gjs -m
//
// workspace-placeholder: the "New window" stand-in.
//
// The desktop menu's "New window" opens this: an ordinary toplevel that the active
// layout places like any app window (a tile, a lane, or a float), showing a grid
// of common apps and every other app behind a search box. Picking one launches it
// with an xdg-activation token and tells the compositor, through
// `Windows1.ReplaceWhenMapped`, that this window stands in for the launch. When the
// app's first window maps, the compositor puts it exactly where this one is and
// closes this one. The order is the point: first the window, then what goes in it.
//
// Run inside the Core's session:  ./run-placeholder.sh

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { desktopAppIcon, onAccentChange } from '../workspace-theme/accent-icons.js';
import { userConfigPath } from '../workspace-theme/config-path.js';
import { installUserTheme } from '../workspace-theme/theme.js';
import { discoverApps, launchingFrom, reportLaunchScreens } from '../workspace-launcher/apps.js';
import { rankApps } from '../workspace-launcher/app-search.js';

let _themeMonitor = null; // keeps the theme file watch alive

const APP_ID = 'org.workspacedesktop.Placeholder';
const COMMON_MAX = 12;
const RECENT_MAX = 12;
// How long to wait for the launched app's window before saying so.
const WAIT_MS = 60_000;

const WINDOWS_IFACE = `
<node><interface name="org.workspacedesktop.Windows1">
  <property name="Windows" type="aa{sv}" access="read"/>
  <method name="ReplaceWhenMapped">
    <arg type="u" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="u" direction="in"/>
  </method>
</interface></node>`;

function stateDir() {
    const dir = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'placeholder']);
    GLib.mkdir_with_parents(dir, 0o700);
    return dir;
}

function readRecent() {
    try {
        const [ok, bytes] = GLib.file_get_contents(GLib.build_filenamev([stateDir(), 'recent.json']));
        if (!ok) return [];
        const list = JSON.parse(new TextDecoder().decode(bytes));
        return Array.isArray(list) ? list.filter((s) => typeof s === 'string').slice(0, RECENT_MAX) : [];
    } catch (e) {
        return [];
    }
}

function noteRecent(id) {
    const list = [id, ...readRecent().filter((r) => r !== id)].slice(0, RECENT_MAX);
    try {
        GLib.file_set_contents(GLib.build_filenamev([stateDir(), 'recent.json']), JSON.stringify(list));
    } catch (e) {
        logError(e, 'workspace-placeholder: could not save recent apps');
    }
}

// The dock's pinned apps: the list the dock keeps (`pins.json` in its state
// directory), or the config's seed defaults before the dock has written one.
function pinnedIds() {
    const pins = GLib.build_filenamev([
        GLib.get_user_state_dir(), 'workspace', 'bar', 'pinned-dock@workspace', 'pins.json',
    ]);
    try {
        const [ok, bytes] = GLib.file_get_contents(pins);
        if (ok) {
            const list = JSON.parse(new TextDecoder().decode(bytes));
            if (Array.isArray(list)) {
                return list
                    .filter((p) => p && p.kind === 'app' && typeof p.app === 'string')
                    .map((p) => p.app);
            }
        }
    } catch (e) {
        // No pins yet: fall through to the config's defaults.
    }
    const path = userConfigPath();
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) return [];
        const cfg = JSON.parse(new TextDecoder().decode(bytes));
        const ids = [];
        for (const bar of Array.isArray(cfg.bars) ? cfg.bars : []) {
            for (const item of Array.isArray(bar.items) ? bar.items : []) {
                if (item?.uuid !== 'pinned-dock@workspace') continue;
                for (const d of Array.isArray(item.settings?.defaults) ? item.settings.defaults : []) {
                    if (typeof d === 'string') ids.push(d);
                }
            }
        }
        return ids;
    } catch (e) {
        return [];
    }
}

const bareId = (app) => (app.info?.get_id?.() || app.id || '').replace(/\.desktop$/, '').toLowerCase();

// Common = recent launches first, then the dock's pins, de-duplicated.
function commonApps(apps) {
    const byId = new Map(apps.map((a) => [bareId(a), a]));
    const out = [];
    for (const id of [...readRecent(), ...pinnedIds()]) {
        const app = byId.get(id.replace(/\.desktop$/, '').toLowerCase());
        if (app && !out.includes(app)) out.push(app);
        if (out.length >= COMMON_MAX) break;
    }
    return out;
}

// Our own pid, to find our window in the compositor's list.
function ownPid() {
    try {
        return Gio.Credentials.new().get_unix_pid();
    } catch (e) {
        const [ok, bytes] = GLib.file_get_contents('/proc/self/stat');
        return ok ? Number(new TextDecoder().decode(bytes).split(' ')[0]) : 0;
    }
}

// The compositor's id for this window: the entry with our app id and pid. Read
// fresh: the property does not announce changes, so the proxy's cache predates
// this window.
function ownWindowId(proxy) {
    const pid = ownPid();
    try {
        const reply = proxy.call_sync(
            'org.freedesktop.DBus.Properties.Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Windows1', 'Windows']),
            Gio.DBusCallFlags.NONE,
            500,
            null,
        );
        const [v] = reply.deep_unpack();
        const entries = v.deep_unpack();
        for (const e of entries) {
            const appId = e.app_id?.deep_unpack?.() ?? e.app_id;
            const epid = Number(e.pid?.deep_unpack?.() ?? e.pid ?? 0);
            if (appId === APP_ID && epid === pid) return Number(e.id?.deep_unpack?.() ?? e.id);
        }
    } catch (e) {
        logError(e, 'workspace-placeholder: could not read Windows1.Windows');
    }
    return 0;
}

// A launch context from this window's display and an xdg-activation token minted
// through it for launching `info`, or a null token when the compositor offers
// none. GDK asks the compositor and round-trips. The same context goes into the
// launch, so a DBus activation carries a token from the same source.
function activationContext(win, info) {
    try {
        const display = win.get_display();
        const ctx = display.get_app_launch_context();
        const token = ctx.get_startup_notify_id(info, []);
        return { ctx, token: typeof token === 'string' && token.length > 0 ? token : null };
    } catch (e) {
        return { ctx: null, token: null };
    }
}

// Terminals, in preference order, for `--launch terminal` (rio's New Terminal:
// the sweep happens first, then the terminal opens in it).
const TERMINAL_IDS = [
    'org.gnome.Ptyxis', 'org.gnome.Console', 'org.gnome.Terminal', 'foot',
    'org.kde.konsole', 'Alacritty', 'com.mitchellh.ghostty', 'kitty', 'xterm',
];

// `--launch <what>`: open an app right away instead of showing the grid.
// `terminal` picks the first installed terminal; anything else is a desktop id.
function launchArg() {
    const args = ARGV ?? [];
    const i = args.indexOf('--launch');
    return i >= 0 && typeof args[i + 1] === 'string' ? args[i + 1] : null;
}

function findLaunchTarget(apps, what) {
    const byId = new Map(apps.map((a) => [bareId(a), a]));
    if (what === 'terminal') {
        for (const id of TERMINAL_IDS) {
            const app = byId.get(id.toLowerCase());
            if (app) return app;
        }
        return null;
    }
    return byId.get(what.replace(/\.desktop$/, '').toLowerCase()) ?? null;
}

reportLaunchScreens(); // the Core knows then which apps showed a window
const app = new Gtk.Application({ application_id: APP_ID, flags: Gio.ApplicationFlags.NON_UNIQUE });

app.connect('activate', () => {
    if (!_themeMonitor) _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });
    const win = new Gtk.ApplicationWindow({ application: app, title: 'New window' });
    win.add_css_class('workspace-placeholder');
    win.set_default_size(720, 520);

    let proxy = null;
    try {
        const Proxy = Gio.DBusProxy.makeProxyWrapper(WINDOWS_IFACE);
        proxy = Proxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Windows');
    } catch (e) {
        logError(e, 'workspace-placeholder: no Windows1 (running outside the Core?)');
    }

    const apps = discoverApps();
    const common = commonApps(apps);

    const root = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);

    const search = new Gtk.SearchEntry({ placeholder_text: 'Type to search apps' });
    search.set_hexpand(true);
    root.append(search);

    const status = new Gtk.Label({ xalign: 0, visible: false, wrap: true });
    status.add_css_class('dim-label');
    root.append(status);

    const scroller = new Gtk.ScrolledWindow({ vexpand: true, hscrollbar_policy: Gtk.PolicyType.NEVER });
    const lists = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    scroller.set_child(lists);
    root.append(scroller);

    let launching = false;
    let waitTimer = 0;
    let launchTimer = 0;

    const appTiles = [];
    const tile = (a) => {
        const btn = new Gtk.Button({ has_frame: false });
        btn.add_css_class('placeholder-app');
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
        const image = a.icon
            ? Gtk.Image.new_from_gicon(a.icon)
            : Gtk.Image.new_from_icon_name('application-x-executable');
        image.set_pixel_size(48);
        if (a.info) appTiles.push({ image, info: a.info });
        v.append(image);
        const label = new Gtk.Label({ label: a.name, max_width_chars: 14, wrap: true, justify: Gtk.Justification.CENTER });
        label.set_lines(2);
        label.set_ellipsize(3); // Pango.EllipsizeMode.END
        v.append(label);
        btn.set_child(v);
        btn.set_size_request(104, 96);
        btn.connect('clicked', () => launch(a));
        btn._app = a;
        return btn;
    };

    const section = (title, items) => {
        const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
        const heading = new Gtk.Label({ label: title, xalign: 0 });
        heading.add_css_class('heading');
        box.append(heading);
        const flow = new Gtk.FlowBox({
            selection_mode: Gtk.SelectionMode.NONE,
            homogeneous: true,
            min_children_per_line: 3,
            max_children_per_line: 8,
            column_spacing: 4,
            row_spacing: 4,
        });
        for (const a of items) flow.append(tile(a));
        box.append(flow);
        box._flow = flow;
        box._heading = heading;
        return box;
    };

    const commonBox = common.length ? section('Common', common) : null;
    if (commonBox) lists.append(commonBox);
    const allBox = section('All apps', apps);
    lists.append(allBox);

    const query = () => search.get_text().trim();
    // While a query is typed: the matches (workspace-launcher/app-search.js) and
    // their places, best first. The list shows them in that order.
    let searching = false;
    let placeOf = new Map();
    const order = new Map(apps.map((a, i) => [a, i]));
    const placeIn = (child) => {
        const a = child.get_child()?._app;
        return a ? (placeOf.get(a) ?? order.get(a) ?? 0) : 0;
    };
    allBox._flow.set_filter_func((child) => {
        const a = child.get_child()?._app;
        return !searching || (!!a && placeOf.has(a));
    });
    allBox._flow.set_sort_func((x, y) => placeIn(x) - placeIn(y));
    const applyFilter = () => {
        const q = query();
        searching = q !== '';
        placeOf = new Map((searching ? rankApps(apps, q) : []).map((a, i) => [a, i]));
        if (commonBox) commonBox.set_visible(q === '');
        allBox._flow.invalidate_filter();
        allBox._flow.invalidate_sort();
    };
    search.connect('search-changed', applyFilter);
    applyFilter();

    const firstVisible = () => {
        if (query()) return rankApps(apps, query(), { limit: 1 })[0] ?? null;
        let child = allBox._flow.get_first_child();
        while (child) {
            if (child.get_child_visible() && child.get_child()?._app) return child.get_child()._app;
            child = child.get_next_sibling();
        }
        return null;
    };
    search.connect('activate', () => {
        const a = firstVisible();
        if (a) launch(a);
    });

    const setBusy = (busy, text) => {
        launching = busy;
        search.set_sensitive(!busy);
        lists.set_sensitive(!busy);
        status.set_visible(!!text);
        status.set_label(text || '');
    };

    function launch(a) {
        if (launching) return;
        const id = proxy ? ownWindowId(proxy) : 0;
        // Without the compositor's id for this window there is nothing to hand
        // over, and the app would open beside a placeholder that stays.
        if (id <= 0) {
            setBusy(false, 'This window is not listed by the compositor yet. Pick the app again in a moment.');
            return;
        }
        const info = a.info
            ?? (a.exec ? Gio.AppInfo.create_from_commandline(a.exec, a.name, Gio.AppInfoCreateFlags.NONE) : null);
        const { ctx, token: minted } = info ? activationContext(win, info) : { ctx: null, token: null };
        let token = minted;
        const hint = a.info?.get_id?.() || a.name || '';
        // Registered before the launch, so a window that maps at once is not
        // missed, and again after it with the launched pid: the compositor lets
        // an app that never presents its token in only from that process.
        const register = (pid) => {
            if (!proxy || id <= 0) return;
            try {
                proxy.ReplaceWhenMappedSync(id, token || '', hint, pid);
            } catch (e) {
                logError(e, 'workspace-placeholder: ReplaceWhenMapped failed; the app opens on its own');
            }
        };
        register(0);
        // A GIO launch through the context mints a token of its own for a DBus
        // activation; it is announced before the launch goes out, so the
        // registration follows it.
        if (ctx) {
            ctx.connect('launch-started', (_c, _info, platformData) => {
                try {
                    const pd = platformData?.deep_unpack?.() || {};
                    const raw = pd['activation-token'] ?? pd['startup-notification-id'];
                    const t = raw && typeof raw.deep_unpack === 'function' ? raw.deep_unpack() : raw;
                    if (typeof t === 'string' && t.length > 0 && t !== token) {
                        token = t;
                        register(0);
                    }
                } catch (e) { /* no token in the launch data */ }
            });
        }
        const env = token ? [`XDG_ACTIVATION_TOKEN=${token}`, `DESKTOP_STARTUP_ID=${token}`] : [];
        let pid = 0;
        let pending = null;
        try {
            const r = launchingFrom(win, () => a.launch(env, ctx));
            if (Number.isInteger(r) && r > 0) pid = r;
            // An AppImage's launch is checked and sent to the Core
            // asynchronously: it resolves to the started pid, or 0.
            else if (r && typeof r.then === 'function') pending = r;
        } catch (e) {
            logError(e, `workspace-placeholder: could not launch ${a.name}`);
            setBusy(false, `${a.name} could not be started.`);
            return;
        }
        if (pid > 0) register(pid);
        noteRecent(bareId(a));
        setBusy(true, `Opening ${a.name}…`);
        if (waitTimer) GLib.source_remove(waitTimer);
        waitTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, WAIT_MS, () => {
            waitTimer = 0;
            setBusy(false, `${a.name} opened no window here. Pick another app, or press Escape.`);
            return GLib.SOURCE_REMOVE;
        });
        if (pending) {
            const timer = waitTimer;
            pending.catch((e) => {
                logError(e, `workspace-placeholder: could not launch ${a.name}`);
                return 0;
            }).then((started) => {
                // A newer launch took over meanwhile: this one is not ours.
                if (waitTimer !== timer) return;
                // The app's window is let in by this pid (and its children).
                if (started > 0) {
                    register(started);
                    return;
                }
                // Refused (the notification says why): the same as a launch
                // that threw.
                GLib.source_remove(waitTimer);
                waitTimer = 0;
                setBusy(false, `${a.name} could not be started.`);
            });
        }
    }

    const keys = new Gtk.EventControllerKey();
    keys.connect('key-pressed', (_c, keyval) => {
        if (keyval === Gdk.KEY_Escape) {
            win.close();
            return true;
        }
        return false;
    });
    win.add_controller(keys);

    const stopAccent = onAccentChange(() => {
        for (const { image, info } of appTiles) {
            const gicon = desktopAppIcon(info);
            if (gicon) image.set_from_gicon(gicon);
            else image.set_from_icon_name('application-x-executable');
        }
    });
    let cleanedUp = false;
    const cleanup = () => {
        if (cleanedUp) return;
        cleanedUp = true;
        stopAccent();
        appTiles.length = 0;
        if (waitTimer) GLib.source_remove(waitTimer);
        if (launchTimer) GLib.source_remove(launchTimer);
        waitTimer = 0;
        launchTimer = 0;
    };
    win.set_child(root);
    win.connect('close-request', () => {
        cleanup();
        return false;
    });
    win.connect('destroy', cleanup);
    win.present();
    search.grab_focus();

    // A launch asked for on the command line runs once the window is up and the
    // compositor lists it, so the hand-over has a placeholder to replace.
    const wanted = launchArg();
    if (wanted) {
        const target = findLaunchTarget(apps, wanted);
        if (!target) {
            setBusy(false, `No app for "${wanted}" is installed. Pick one instead.`);
        } else {
            // Wait until the compositor lists this window (bounded), so the launch
            // has a placeholder to replace. Without a window id there is nothing to
            // hand over, and an app launched anyway would open beside a placeholder
            // that stays; the grid stays up for a pick instead, which registers the
            // hand-over once the id is there.
            let tries = 0;
            launchTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 250, () => {
                tries += 1;
                if (proxy && ownWindowId(proxy) > 0) {
                    launchTimer = 0;
                    launch(target);
                    return GLib.SOURCE_REMOVE;
                }
                if (tries >= 16) {
                    launchTimer = 0;
                    setBusy(false, `The compositor has not listed this window yet. Pick "${target.name}" to open it here.`);
                    return GLib.SOURCE_REMOVE;
                }
                return GLib.SOURCE_CONTINUE;
            });
        }
    }
});

app.run([]);
