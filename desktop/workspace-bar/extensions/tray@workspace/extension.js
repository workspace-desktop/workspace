import { dockItemAt } from '../../indicators.js';
import { barPopover, clearPopoverChild } from '../../popover.js';

// System tray — StatusNotifierItem / KStatusNotifierItem / AppIndicator host.
//
// Two acquisition modes, decided at enable():
//  - The org.kde.StatusNotifierWatcher name is FREE (a real Workspace session): own it
//    and implement the watcher — apps register their items directly with us.
//  - The name is TAKEN (nested under another shell sharing the session bus): register
//    as a HOST with the existing watcher and mirror its item list.
//
// Each item renders as a small square icon (themed name or ARGB32 pixmap). LEFT click
// calls the item's Activate (or opens its menu when the item declares ItemIsMenu);
// RIGHT click routes through the bar's item context menu (inbar) and shows the app's
// REAL menu: a minimal com.canonical.dbusmenu client caches each item's layout
// (top level + one submenu depth, refreshed on LayoutUpdated) and clicking an entry
// sends the dbusmenu "clicked" event. Items without a dbusmenu fall back to the SNI
// ContextMenu(x, y) call.
//
// `maxIcons` (persisted in this extension's dataDir) caps the visible row; the rest
// collapse behind a pan-down arrow whose popover lists icon + title rows (left click
// activates; known limit: overflow rows don't offer the per-app menu yet — raise the
// cap to reach an app's menu).

const WATCHER_NAME = 'org.kde.StatusNotifierWatcher';
const WATCHER_PATH = '/StatusNotifierWatcher';
const ITEM_IFACE = 'org.kde.StatusNotifierItem';
const MENU_IFACE = 'com.canonical.dbusmenu';

const WATCHER_XML = `
<node>
  <interface name="org.kde.StatusNotifierWatcher">
    <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
    <method name="RegisterStatusNotifierHost"><arg type="s" direction="in"/></method>
    <property name="RegisteredStatusNotifierItems" type="as" access="read"/>
    <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
    <property name="ProtocolVersion" type="i" access="read"/>
    <signal name="StatusNotifierItemRegistered"><arg type="s"/></signal>
    <signal name="StatusNotifierItemUnregistered"><arg type="s"/></signal>
    <signal name="StatusNotifierHostRegistered"/>
  </interface>
</node>`;

export function enable(ctx) {
    const { Gtk, Gdk, Gio, GLib } = ctx;
    const bus = Gio.DBus.session;

    // --- settings ---------------------------------------------------------------------
    const settingsPath = GLib.build_filenamev([ctx.dataDir, 'settings.json']);
    let maxIcons = 5;
    try {
        const [ok, bytes] = GLib.file_get_contents(settingsPath);
        const parsed = ok ? JSON.parse(new TextDecoder().decode(bytes)) : null;
        if (Number.isInteger(parsed?.maxIcons) && parsed.maxIcons > 0) maxIcons = parsed.maxIcons;
    } catch (e) {
        // defaults
    }
    const saveSettings = () => {
        try {
            GLib.file_set_contents(settingsPath, `${JSON.stringify({ maxIcons }, null, 2)}\n`);
        } catch (e) {
            ctx.logError(e, 'tray: could not write settings.json');
        }
    };

    // --- state ------------------------------------------------------------------------
    // key "service|path" -> { service, path, iconName, pixmap: Gdk.Texture|null, title,
    //   itemIsMenu, menuPath, menu: [{id,label,enabled,children:[...]}], watchId }
    const items = new Map();
    const box = new Gtk.Box({ spacing: 2 });
    let visibleOrder = []; // keys in on-screen order (row first, then overflow)
    let render = () => {};

    // A hostile/looping app can register unbounded items; hard-cap the tracked set so
    // it can never exhaust the bar's memory or the dbus match-rule quota.
    const MAX_ITEMS = 64;
    const canonKey = (service, path) => `${service}|${path}`;

    // Untrusted string from an SNI/dbusmenu variant: anything not a real string
    // (an app sending Title/IconName as an int) becomes '' rather than reaching a GTK
    // setter that throws on a non-string.
    const str = (v) => (typeof v === 'string' ? v : '');

    // SNI IconThemePath support. The path is untrusted app input: require an
    // absolute path to an existing DIRECTORY, cap the count (a hostile app must
    // not grow the icon theme's search list without bound), and dedup.
    const _iconPaths = new Set();
    const MAX_ICON_PATHS = 32;
    const iconTheme = () => Gtk.IconTheme.get_for_display(Gdk.Display.get_default());
    const addIconSearchPath = (p) => {
        if (!p || !p.startsWith('/') || _iconPaths.has(p)) return;
        if (_iconPaths.size >= MAX_ICON_PATHS) return;
        try {
            if (!GLib.file_test(p, GLib.FileTest.IS_DIR)) return;
            iconTheme().add_search_path(p);
            _iconPaths.add(p);
        } catch (e) { /* an unusable path just means the pixmap fallback */ }
    };
    const iconThemeHasIcon = (name) => {
        try {
            return iconTheme().has_icon(name);
        } catch (e) {
            return false;
        }
    };

    // Coalesced, exception-contained render: SNI apps emit a burst of signals per
    // change, and each triggers a refresh — debounce so the row rebuilds once, and
    // never let a render throw escape (it runs from raw bus/name-watch callbacks that
    // the host's guard() does not wrap).
    let renderPending = 0;
    let disposed = false; // set in onCleanup so a late removeItem can't re-arm the timer
    const scheduleRender = () => {
        if (disposed || renderPending) return;
        renderPending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 30, () => {
            renderPending = 0;
            try {
                render();
            } catch (e) {
                ctx.logError(e, 'tray: render failed');
            }
            return GLib.SOURCE_REMOVE;
        });
    };

    // --- SNI property helpers -----------------------------------------------------------
    const getProps = (service, path, cb) => {
        bus.call(
            service, path, 'org.freedesktop.DBus.Properties', 'GetAll',
            new GLib.Variant('(s)', [ITEM_IFACE]), null, Gio.DBusCallFlags.NONE, -1, null,
            (conn, res) => {
                let props = null;
                try {
                    props = conn.call_finish(res).deepUnpack()[0];
                } catch (e) {
                    props = null; // item vanished mid-read
                }
                cb(props); // OUTSIDE the try: a throw in cb must not re-enter cb(null)
            }
        );
    };

    // Largest ARGB32 pixmap -> RGBA Gdk.MemoryTexture (SNI pixmaps are network order).
    // We display at 18px, so a hostile app can't force a giant allocation + swizzle
    // loop on the main thread: reject anything past PIXMAP_MAX on either axis (a valid
    // multi-megapixel icon is nonsense at tray size anyway).
    const PIXMAP_MAX = 256;
    const textureFromPixmaps = (pixmaps) => {
        try {
            if (!Array.isArray(pixmaps) || !pixmaps.length) return null;
            const usable = pixmaps.filter(
                (p) => Array.isArray(p) && p[0] > 0 && p[1] > 0 && p[0] <= PIXMAP_MAX && p[1] <= PIXMAP_MAX
            );
            if (!usable.length) return null;
            const [w, h, data] = usable.reduce((a, b) => (b[0] * b[1] > a[0] * a[1] ? b : a));
            if (!(w > 0 && h > 0) || !data || data.length < w * h * 4) return null;
            const rgba = new Uint8Array(w * h * 4);
            for (let i = 0; i < w * h; i++) {
                rgba[i * 4 + 0] = data[i * 4 + 1];
                rgba[i * 4 + 1] = data[i * 4 + 2];
                rgba[i * 4 + 2] = data[i * 4 + 3];
                rgba[i * 4 + 3] = data[i * 4 + 0];
            }
            return Gdk.MemoryTexture.new(w, h, Gdk.MemoryFormat.R8G8B8A8, GLib.Bytes.new(rgba), w * 4);
        } catch (e) {
            return null; // malformed pixmap -> themed/generic icon instead
        }
    };

    // --- dbusmenu client ----------------------------------------------------------------
    const stripMnemonic = (s) => (typeof s === 'string' ? s.replace(/_(?=.)/g, '') : '');

    // A hostile dbusmenu server controls the actual reply (the requested depth is a
    // hint), so bound both depth and total node count — a deep tree would overflow the
    // stack, a broad one would build thousands of Gtk.Buttons on right-click.
    const MENU_MAX_DEPTH = 8;
    const MENU_MAX_NODES = 256;
    const parseLayout = (node, depth, budget) => {
        // node: (i a{sv} av)
        const [id, props, children] = node;
        const get = (k, d) => (props[k] !== undefined ? props[k].deepUnpack() : d);
        const kids =
            depth >= MENU_MAX_DEPTH
                ? []
                : (children || []).flatMap((v) => {
                      if (budget.n >= MENU_MAX_NODES) return [];
                      budget.n += 1;
                      return [parseLayout(v.deepUnpack(), depth + 1, budget)];
                  });
        return {
            id,
            label: stripMnemonic(get('label', '')),
            type: get('type', 'standard'),
            enabled: get('enabled', true) !== false,
            visible: get('visible', true) !== false,
            // A lazy server returns children-display 'submenu' with EMPTY children;
            // such placeholders must not surface as clickable leaves.
            lazySubmenu: get('children-display', '') === 'submenu',
            children: kids,
        };
    };

    const fetchMenu = (it) => {
        if (!it.menuPath) return;
        bus.call(
            it.service, it.menuPath, MENU_IFACE, 'GetLayout',
            new GLib.Variant('(iias)', [0, 2, ['label', 'enabled', 'visible', 'type', 'children-display']]),
            null, Gio.DBusCallFlags.NONE, -1, null,
            (conn, res) => {
                try {
                    const [, layout] = conn.call_finish(res).deepUnpack();
                    it.menu = parseLayout(layout, 0, { n: 0 }).children;
                } catch (e) {
                    it.menu = null; // no dbusmenu -> ContextMenu(x,y) fallback
                }
            }
        );
    };

    const menuEvent = (it, id) => {
        bus.call(
            it.service, it.menuPath, MENU_IFACE, 'Event',
            new GLib.Variant('(isvu)', [id, 'clicked', new GLib.Variant('s', ''), Math.floor(Date.now() / 1000)]),
            null, Gio.DBusCallFlags.NONE, -1, null,
            (conn, res) => {
                try {
                    conn.call_finish(res);
                } catch (e) {
                    ctx.log(`tray: menu event failed for ${it.title || it.service}`);
                }
            }
        );
    };

    // Flatten a cached dbusmenu into the bar's flat context-menu shape. One submenu
    // level ("Parent ▸ Child"), separators and hidden/disabled entries skipped.
    const menuEntries = (it) => {
        const out = [];
        const walk = (nodes, prefix) => {
            for (const n of nodes) {
                if (!n.visible || n.type === 'separator') continue;
                const label = prefix ? `${prefix} ▸ ${n.label}` : n.label;
                if (n.children.length) walk(n.children, label);
                else if (n.lazySubmenu) continue; // unfetched lazy submenu — not actionable
                else if (n.enabled && n.label) out.push({ label, activate: () => menuEvent(it, n.id) });
            }
        };
        walk(it.menu || [], '');
        return out;
    };

    // --- item lifecycle -----------------------------------------------------------------
    const sniCall = (it, method) => {
        bus.call(
            it.service, it.path, ITEM_IFACE, method,
            new GLib.Variant('(ii)', [0, 0]), null, Gio.DBusCallFlags.NONE, -1, null,
            (conn, res) => {
                try {
                    conn.call_finish(res);
                } catch (e) {
                    // many items implement only a subset — a failed Activate is not an error
                }
            }
        );
    };

    const refreshItem = (key) => {
        const it = items.get(key);
        if (!it) return;
        getProps(it.service, it.path, (props) => {
            if (!items.has(key)) return;
            if (!props) {
                removeItem(key);
                return;
            }
            const get = (k) => (props[k] !== undefined ? props[k].deepUnpack() : undefined);
            // Every value coerced at ingestion — a hostile app sending Title/IconName
            // as a non-string can't reach a GTK setter that would throw.
            it.title = str(get('Title')) || str(get('Id')) || it.service;
            it.iconName = str(get('IconName'));
            // IconThemePath: apps like Discord and JetBrains Toolbox drop their
            // icon into a PRIVATE directory and name it here — without adding
            // that dir to the icon theme's search path the name never resolves
            // and the item renders blank (user report). Bounded + deduped.
            const themePath = str(get('IconThemePath'));
            if (themePath) addIconSearchPath(themePath);
            // Pixmap fallback when there's no name OR the name doesn't resolve
            // (a theme miss must degrade to the app-provided bitmap, not blank).
            const resolvable = it.iconName && iconThemeHasIcon(it.iconName);
            it.pixmap = resolvable ? null : textureFromPixmaps(get('IconPixmap'));
            // Unresolvable name + no pixmap → clear the name too, so the widget
            // falls through to the generic-executable glyph instead of a blank
            // (bot review).
            if (!resolvable) it.iconName = '';
            it.itemIsMenu = get('ItemIsMenu') === true;
            const menu = get('Menu');
            it.menuPath = typeof menu === 'string' && menu !== '/' ? menu : null;
            fetchMenu(it);
            scheduleRender();
        });
    };

    // Returns true if the item is now tracked (newly added or already present), false if
    // it was rejected by the cap — the watcher must not advertise what it didn't take.
    const addItem = (service, path, registration = null) => {
        const key = canonKey(service, path);
        if (items.has(key)) return true;
        if (items.size >= MAX_ITEMS) {
            ctx.log(`tray: at ${MAX_ITEMS} items, ignoring ${key}`);
            return false;
        }
        // `registration` is the exact string re-exposed via RegisteredStatusNotifierItems
        // (watcher mode only) — kept so departure can prune it and signal Unregistered.
        const it = { service, path, registration, title: service, iconName: '', pixmap: null, itemIsMenu: false, menuPath: null, menu: null };
        items.set(key, it);
        // The item's signals say "re-read me" (SNI items rarely emit PropertiesChanged).
        it.signalId = bus.signal_subscribe(
            service, ITEM_IFACE, null, path, null, Gio.DBusSignalFlags.NONE,
            () => refreshItem(key)
        );
        it.menuSignalId = bus.signal_subscribe(
            service, MENU_IFACE, 'LayoutUpdated', null, null, Gio.DBusSignalFlags.NONE,
            () => fetchMenu(it)
        );
        // Drop the item when its owner leaves the bus.
        it.watchId = Gio.bus_watch_name(
            Gio.BusType.SESSION, service, Gio.BusNameWatcherFlags.NONE,
            null, () => removeItem(key)
        );
        refreshItem(key);
        return true;
    };

    const removeItem = (key) => {
        const it = items.get(key);
        if (!it) return;
        items.delete(key);
        if (it.signalId) bus.signal_unsubscribe(it.signalId);
        if (it.menuSignalId) bus.signal_unsubscribe(it.menuSignalId);
        if (it.watchId) Gio.bus_unwatch_name(it.watchId);
        // Watcher mode: stop advertising the departed item and tell mirroring hosts.
        if (it.registration) {
            const at = registered.indexOf(it.registration);
            if (at >= 0) registered.splice(at, 1);
            exported?.emit_signal('StatusNotifierItemUnregistered', new GLib.Variant('(s)', [it.registration]));
        }
        scheduleRender();
    };

    // A well-formed D-Bus object path: leading '/', dot-free components of [A-Za-z0-9_].
    // A malformed path handed to signal_subscribe / bus_watch_name / bus.call spams
    // GLib CRITICALs (and can throw out of the raw, unguarded Register handler), so a
    // garbage registration is dropped here instead.
    const validPath = (p) => typeof p === 'string' && /^\/([A-Za-z0-9_]+(\/[A-Za-z0-9_]+)*)?$/.test(p);

    // A well-formed D-Bus BUS NAME (g_dbus_is_name rules): unique (":1.42", elements may
    // start with a digit) or well-known ("org.foo.Bar", elements must not). Passing an
    // invalid name as the `sender`/`name`/`bus_name` of signal_subscribe / bus_watch_name
    // / bus.call is what spams the "assertion 'g_dbus_is_name (...)' failed" CRITICALs, so
    // the service is validated before it can reach any bus call.
    const UNIQUE_NAME = /^:[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)*$/;
    const WELL_KNOWN_NAME = /^[A-Za-z_-][A-Za-z0-9_-]*(\.[A-Za-z_-][A-Za-z0-9_-]*)+$/;
    const validBusName = (n) =>
        typeof n === 'string' && n.length > 0 && n.length <= 255 &&
        (UNIQUE_NAME.test(n) || WELL_KNOWN_NAME.test(n));

    // A registered item, from a Register call OR a watcher's RegisteredStatusNotifierItems.
    // Formats seen in the wild:
    //   ":1.5@/org/ayatana/NotificationItem/x"  GNOME's watcher joins service + path with '@'
    //   "org.foo"                               well-known name, default /StatusNotifierItem
    //   "org.foo/Path" / ":1.5/Path"            appindicator service/path convention
    //   "/Path"                                 sender-relative path (service is the caller)
    // '@' is not legal in a bus name, so splitting on it first is unambiguous. Both the
    // service (as a bus name) and the path are validated so a malformed registration —
    // e.g. GNOME's "@"-joined form, which the old '/'-only split mangled into ":1.5@" —
    // can't reach the bus calls below and flood CRITICALs.
    const resolveRegistration = (arg, sender) => {
        if (typeof arg !== 'string' || !arg) return null;
        let service, path;
        const at = arg.indexOf('@');
        if (at >= 0) {
            service = arg.slice(0, at);
            path = arg.slice(at + 1);
        } else if (arg.startsWith('/')) {
            service = sender;
            path = arg;
        } else {
            const slash = arg.indexOf('/');
            if (slash > 0) {
                service = arg.slice(0, slash);
                path = arg.slice(slash);
            } else {
                service = arg;
                path = '/StatusNotifierItem';
            }
        }
        return validBusName(service) && validPath(path) ? { service, path } : null;
    };

    // --- watcher OR host ------------------------------------------------------------------
    let ownId = 0;
    let hostOwnId = 0;
    let exported = null;
    let watcherSubs = [];
    const registered = []; // watcher mode: the service strings we re-expose

    const becomeWatcher = () => {
        const impl = {
            RegisterStatusNotifierItemAsync([arg], invocation) {
                const r = resolveRegistration(arg, invocation.get_sender());
                invocation.return_value(null);
                if (!r) return;
                const reg = `${r.service}${r.path}`;
                if (registered.includes(reg)) return; // dedup: a re-register must not grow the array
                // Advertise + signal ONLY what we actually took: addItem enforces the
                // item cap, so a rejected item must not leave a phantom in `registered`.
                if (!addItem(r.service, r.path, reg)) return;
                registered.push(reg);
                exported?.emit_signal('StatusNotifierItemRegistered', new GLib.Variant('(s)', [reg]));
            },
            RegisterStatusNotifierHostAsync(_args, invocation) {
                invocation.return_value(null);
                exported?.emit_signal('StatusNotifierHostRegistered', null);
            },
            get RegisteredStatusNotifierItems() {
                return registered.slice();
            },
            get IsStatusNotifierHostRegistered() {
                return true; // we render what we register
            },
            get ProtocolVersion() {
                return 0;
            },
        };
        exported = Gio.DBusExportedObject.wrapJSObject(WATCHER_XML, impl);
        exported.export(bus, WATCHER_PATH);
    };

    const becomeHost = () => {
        // Mirror the existing watcher's items and follow its registration signals.
        const readItems = () => {
            bus.call(
                WATCHER_NAME, WATCHER_PATH, 'org.freedesktop.DBus.Properties', 'Get',
                new GLib.Variant('(ss)', [WATCHER_NAME, 'RegisteredStatusNotifierItems']),
                null, Gio.DBusCallFlags.NONE, -1, null,
                (conn, res) => {
                    try {
                        const [value] = conn.call_finish(res).deepUnpack();
                        for (const s of value.deepUnpack()) {
                            const r = resolveRegistration(s, null);
                            if (r && r.service) addItem(r.service, r.path);
                        }
                    } catch (e) {
                        // watcher without the property — items arrive via signals only
                    }
                }
            );
        };
        watcherSubs.push(
            bus.signal_subscribe(
                null, WATCHER_NAME, 'StatusNotifierItemRegistered', WATCHER_PATH, null,
                Gio.DBusSignalFlags.NONE,
                (_c, sender, _p, _i, _s, params) => {
                    const r = resolveRegistration(params.deepUnpack()[0], sender);
                    if (r && r.service) addItem(r.service, r.path);
                }
            )
        );
        // Announce ourselves as a host (spec politeness; GNOME's watcher accepts any name).
        const hostName = `org.kde.StatusNotifierHost-workspace-${GLib.get_monotonic_time() % 100000}`;
        hostOwnId = Gio.bus_own_name(Gio.BusType.SESSION, hostName, Gio.BusNameOwnerFlags.NONE,
            null,
            () => {
                bus.call(
                    WATCHER_NAME, WATCHER_PATH, WATCHER_NAME, 'RegisterStatusNotifierHost',
                    new GLib.Variant('(s)', [hostName]), null, Gio.DBusCallFlags.NONE, -1, null,
                    (conn, res) => {
                        try {
                            conn.call_finish(res);
                        } catch (e) {
                            // watcher may reject hosts; item mirroring still works
                        }
                        readItems();
                    }
                );
            },
            null);
    };

    // Slot semantics matter: bus_acquired fires on CONNECTION (always — export the
    // object there so it exists before any grant), name_acquired only when the name
    // is actually ours, name_lost when it is taken/lost (including later transitions).
    let hostMode = false;
    ownId = Gio.bus_own_name(
        Gio.BusType.SESSION, WATCHER_NAME, Gio.BusNameOwnerFlags.NONE,
        () => becomeWatcher(), // export only; harmless while the name belongs to another
        () => {
            ctx.log('tray: owning StatusNotifierWatcher');
        },
        () => {
            if (!hostMode) {
                hostMode = true; // taken (nested under another shell) -> mirror as a host
                becomeHost();
            }
        }
    );

    // --- UI --------------------------------------------------------------------------------
    const ICON = 18;
    const iconWidget = (it) => {
        let img;
        if (it.iconName) {
            img = Gtk.Image.new_from_icon_name(it.iconName);
        } else if (it.pixmap) {
            img = Gtk.Image.new_from_paintable(it.pixmap);
        } else {
            img = Gtk.Image.new_from_icon_name('application-x-executable-symbolic');
        }
        img.set_pixel_size(ICON);
        return img;
    };

    const leftClick = (it) => {
        // ItemIsMenu says "my only interaction is the menu": route left = right there.
        if (it.itemIsMenu) return; // inbar's right-click path renders it; a left click no-ops
        sniCall(it, 'Activate');
    };

    let overflowMore = null;
    const clearOverflow = () => {
        if (!overflowMore) return;
        const pop = overflowMore.get_popover();
        if (pop) {
            pop.popdown();
            clearPopoverChild(pop);
            overflowMore.set_popover(null);
        }
        overflowMore = null;
    };

    render = () => {
        clearOverflow();
        for (let c = box.get_first_child(); c; c = box.get_first_child()) box.remove(c);
        const all = [...items.entries()];
        visibleOrder = all.map(([k]) => k);
        const row = all.slice(0, maxIcons);
        const rest = all.slice(maxIcons);
        for (const [, it] of row) {
            const btn = new Gtk.Button({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
            btn.add_css_class('flat');
            btn.add_css_class('taskbar-item');
            btn.add_css_class('tray-item');
            btn.set_tooltip_text(it.title);
            btn.set_child(iconWidget(it));
            btn.connect('clicked', () => leftClick(it));
            box.append(btn);
        }
        if (rest.length) {
            const more = new Gtk.MenuButton({
                icon_name: 'pan-down-symbolic',
                halign: Gtk.Align.CENTER,
                valign: Gtk.Align.CENTER,
            });
            more.add_css_class('flat');
            more.add_css_class('taskbar-item');
            more.set_tooltip_text(`${rest.length} more`);
            const pop = barPopover(Gtk);
            pop.add_css_class('workspace-menu');
            const list = new Gtk.Box({
                orientation: Gtk.Orientation.VERTICAL,
                spacing: 2,
                margin_top: 6,
                margin_bottom: 6,
                margin_start: 6,
                margin_end: 6,
            });
            for (const [, it] of rest) {
                const b = new Gtk.Button();
                b.add_css_class('flat');
                const h = new Gtk.Box({ spacing: 8 });
                h.append(iconWidget(it));
                h.append(new Gtk.Label({ label: it.title, xalign: 0, hexpand: true }));
                b.set_child(h);
                b.connect('clicked', () => {
                    pop.popdown();
                    leftClick(it);
                });
                list.append(b);
            }
            pop.set_child(list);
            more.set_popover(pop);
            overflowMore = more;
            box.append(more);
        }
    };
    render();

    // Hot-reload safety: release every bus-side registration when this instance is
    // torn down — a retired closure must not keep owning the watcher name or keep
    // resurrecting items into a dead widget tree.
    ctx.onCleanup(() => {
        // Stop rendering FIRST: cancel the pending debounce and block re-arming, so the
        // removeItem loop below (which calls scheduleRender) can't leave a timer that
        // fires ~30ms later into a disposed widget tree.
        disposed = true;
        clearOverflow();
        if (renderPending) {
            GLib.source_remove(renderPending);
            renderPending = 0;
        }
        if (ownId) Gio.bus_unown_name(ownId);
        if (hostOwnId) Gio.bus_unown_name(hostOwnId);
        if (exported) {
            try {
                exported.unexport();
            } catch (e) {
                // already gone with the connection
            }
        }
        for (const id of watcherSubs) bus.signal_unsubscribe(id);
        watcherSubs = [];
        for (const key of [...items.keys()]) removeItem(key);
    });

    // Right-click: the app's REAL menu for the icon under the cursor, then tray settings.
    const itemAt = (x, y) => {
        const vertical = ctx.barEdge === 'left' || ctx.barEdge === 'right';
        const key = dockItemAt(box, visibleOrder.slice(0, maxIcons), vertical, x, y);
        return key ? items.get(key) || null : null;
    };

    const SIZES = [3, 5, 8, 12];
    const settingsEntry = () => ({
        label: `Max icons: ${maxIcons} (cycle)`,
        activate: () => {
            maxIcons = SIZES[(SIZES.indexOf(maxIcons) + 1) % SIZES.length] || 5;
            saveSettings();
            render();
        },
    });

    return {
        widget: box,
        contextMenu: (x, y) => {
            const it = itemAt(typeof x === 'number' ? x : -1, typeof y === 'number' ? y : -1);
            if (!it) return [settingsEntry()];
            const entries = it.menu?.length
                ? menuEntries(it)
                : [{ label: `Menu of ${it.title}`, activate: () => sniCall(it, 'ContextMenu') }];
            entries.push(settingsEntry());
            return entries;
        },
    };
}

export function disable() {
    // Bus names, signal subscriptions and item watches are released by the
    // ctx.onCleanup registered in enable(); nothing global to free here.
}
