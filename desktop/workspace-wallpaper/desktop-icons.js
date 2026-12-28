// Desktop icons — the contents of ~/Desktop rendered on the wallpaper surface,
// with optional macOS-style STACKS (files auto-grouped by kind; folders stay
// individual). Lives entirely in workspace-wallpaper process: the background layer
// already receives pointer input (the right-click desktop menu rides on it), so
// icons need no compositor support — and an icons crash can only ever take down
// the wallpaper, which the supervisor respawns.
//
// Config: `wallpaper.desktop = { icons: bool, stacks: bool }` (see CONFIG.md).
// Hot-toggling comes free: any wallpaper-section change restarts the daemon.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';

// The launcher's Core-safe spawn: Exec spawned directly with the layer-shell
// LD_PRELOAD shim stripped, so opened apps land on the CORE's display instead
// of being handed to the host session by DBus activation (and GTK2/3/Qt apps
// don't crash under the GTK4 shim).
import { launchContext, spawnOnCore } from '../workspace-launcher/apps.js';
// The dock's pin list, shared with the bar (pins.json in the dock's state dir).
import { addPins, dockConfigured, isPinned, pinsPath, removePin } from '../workspace-bar/pins.js';
import { desktopAppIcon, onAccentChange } from '../workspace-theme/accent-icons.js';
import { wrapTip } from '../workspace-theme/tooltip.js';

// Category → the kinds macOS groups by. Order = display order of the stacks.
const STACK_ORDER = ['Folders', 'Images', 'Documents', 'Videos', 'Music', 'Archives', 'Apps', 'Other'];
const KIND_EXTS = {
    Images: ['.jpg', '.jpeg', '.png', '.webp', '.bmp', '.gif', '.svg', '.tiff', '.heic', '.avif'],
    Documents: ['.pdf', '.txt', '.md', '.odt', '.ods', '.odp', '.doc', '.docx', '.xls', '.xlsx', '.ppt', '.pptx', '.csv', '.rtf'],
    Videos: ['.mp4', '.mkv', '.webm', '.avi', '.mov', '.m4v', '.ogv'],
    Music: ['.mp3', '.flac', '.ogg', '.oga', '.opus', '.wav', '.m4a', '.aac'],
    Archives: ['.zip', '.tar', '.gz', '.xz', '.bz2', '.zst', '.7z', '.rar', '.deb', '.rpm'],
};

function kindOf(entry) {
    if (entry.isDir) return 'Folders';
    if (entry.appInfo) return 'Apps';
    const n = entry.name.toLowerCase();
    for (const [kind, exts] of Object.entries(KIND_EXTS)) {
        if (exts.some((e) => n.endsWith(e))) return kind;
    }
    return 'Other';
}

// The user's Desktop directory. Created on demand: enabling the feature on a
// system without one (GNOME hasn't shipped it for years) should just work.
function desktopDir() {
    const d = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DESKTOP)
        || GLib.build_filenamev([GLib.get_home_dir(), 'Desktop']);
    GLib.mkdir_with_parents(d, 0o755);
    return d;
}

// One pass over the Desktop dir → [{ name, path, isDir, icon, label, appInfo }].
// Hidden files skipped; .desktop launchers show their app identity (icon + display
// name, launch = the app) like every desktop shell does. Errors → empty list —
// an unreadable Desktop must never take the wallpaper down.
function listDesktop(dir) {
    const out = [];
    let en = null;
    try {
        const myUid = new Gio.Credentials().get_unix_user();
        en = Gio.File.new_for_path(dir).enumerate_children(
            'standard::name,standard::display-name,standard::type,standard::icon,standard::is-hidden,unix::uid,unix::mode',
            Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = en.next_file(null)) !== null) {
            if (info.get_is_hidden()) continue;
            const type = info.get_file_type();
            if (type !== Gio.FileType.REGULAR && type !== Gio.FileType.DIRECTORY
                && type !== Gio.FileType.SYMBOLIC_LINK) continue; // no FIFOs/sockets
            const name = info.get_name();
            const path = GLib.build_filenamev([dir, name]);
            const entry = {
                name,
                path,
                isDir: type === Gio.FileType.DIRECTORY,
                icon: info.get_icon(),
                label: info.get_display_name() || name,
                appInfo: null,
            };
            if (name.endsWith('.desktop')) {
                // TRUST GATE (mirrors GNOME's launcher semantics and the shell's
                // extension gate): a .desktop file only gets launcher treatment —
                // the app's name/icon, double-click EXECUTES Exec — when it is
                // OUR file, executable, and not group/world-writable. A freshly
                // downloaded launcher fails the executable bit and renders as the
                // plain file it is, instead of executing attacker-chosen commands
                // behind an attacker-chosen icon.
                const uid = info.get_attribute_uint32('unix::uid');
                const fmode = info.get_attribute_uint32('unix::mode');
                const trusted = uid === myUid && (fmode & 0o100) !== 0 && (fmode & 0o022) === 0;
                // new_from_filename returns null for unparseable files (no throw).
                const app = trusted ? Gio.DesktopAppInfo.new_from_filename(path) : null;
                if (app) {
                    entry.appInfo = app;
                    entry.label = app.get_display_name() || entry.label;
                    entry.icon = desktopAppIcon(app) || entry.icon;
                }
            }
            out.push(entry);
        }
    } catch (e) {
        logError(e, 'workspace-wallpaper: could not read the Desktop folder');
    } finally {
        // Always close the enumerator, even on a mid-loop throw — otherwise a
        // monitor-driven rebuild storm leaks fds (bot review).
        if (en) { try { en.close(null); } catch (e2) { /* already closed */ } }
    }
    // Folders first, then files, each alphabetical — the classic arrangement.
    out.sort((a, b) => (a.isDir === b.isDir ? a.label.localeCompare(b.label) : a.isDir ? -1 : 1));
    return out;
}

// The dock pin for a desktop item: a file or folder pins as itself. A trusted
// launcher pins as the installed app it is a copy of, when it starts the same
// command. One for an app that is not installed, or with an Exec of its own, has
// no pin: the pin would start something else, and as a file it would only open
// in a text editor.
function dockPinFor(entry) {
    if (!entry.appInfo) return { kind: 'file', path: entry.path };
    const base = GLib.path_get_basename(entry.path);
    try {
        const installed = Gio.DesktopAppInfo.new(base);
        if (!installed || installed.get_commandline() !== entry.appInfo.get_commandline()) return null;
        return { kind: 'app', app: base.slice(0, -'.desktop'.length) };
    } catch (e) {
        return null;
    }
}

function launchEntry(entry) {
    try {
        if (entry.appInfo) {
            spawnOnCore(entry.appInfo);
            return;
        }
        // Resolve the default handler ourselves and spawn its Exec with the
        // file — launch_default_for_uri would inherit our LD_PRELOAD and can
        // DBus-activate the handler on the HOST session (see spawnOnCore).
        const info = Gio.File.new_for_path(entry.path)
            .query_info('standard::content-type', Gio.FileQueryInfoFlags.NONE, null);
        const handler = Gio.AppInfo.get_default_for_type(info.get_content_type(), false);
        if (handler) {
            spawnOnCore(handler, [entry.path]);
        } else {
            // No registered handler: the GIO fallback beats refusing to open. Its
            // context strips the layer-shell preload and the shell defaults too.
            Gio.AppInfo.launch_default_for_uri(Gio.File.new_for_path(entry.path).get_uri(), launchContext());
        }
    } catch (e) {
        logError(e, `workspace-wallpaper: could not open ${entry.path}`);
    }
}

// Every currently-OPEN icon popover (context menus, stack grids), so the
// wallpaper can pop them all down before re-parenting the icons layer — a
// workspace-swap re-raise unrealizes the subtree, and an open popover riding
// through that produces GTK criticals.
const _openPopovers = new Set();
export function closeDesktopPopovers() {
    for (const pop of [..._openPopovers]) {
        try { pop.popdown(); } catch (e) { /* already gone */ }
    }
    _openPopovers.clear();
}

// One popover per owner widget, created lazily and kept parented until the
// owner is destroyed (rapid clicks re-use it instead of stacking grab-fighting
// copies; no deferred unparent that could outlive the tile).
function ensurePopover(owner, build) {
    if (!owner._pop) {
        const pop = build();
        pop.set_parent(owner);
        pop.connect('closed', () => _openPopovers.delete(pop));
        owner.connect('destroy', () => {
            _openPopovers.delete(pop);
            pop.unparent();
            owner._pop = null;
        });
        owner._pop = pop;
    }
    _openPopovers.add(owner._pop);
    return owner._pop;
}

// Icon-grid label + hover CSS. White text with a soft dark shadow reads on any
// wallpaper (GNOME's desktop-icons do the same); the hover pill matches both
// themes. The Stack popover is a shell popover like the bar's (.workspace-menu
// in bar.js): @workspace_panel_bg is translucent while the compositor blurs
// behind it (Core1.BlurActive) and nearly opaque when it does not, and its
// tiles take the panel's text colour instead of the wallpaper look. One
// provider per display (idempotent across rebuilds).
function installIconsCss() {
    const display = Gdk.Display.get_default();
    if (!display || display._workspaceDesktopIconsCss) return;
    const css = new Gtk.CssProvider();
    css.load_from_string(`
        .desktop-icon { border-radius: 12px; padding: 6px; }
        .desktop-icon:hover { background-color: alpha(white, 0.14); }
        .desktop-icon label {
            color: white;
            text-shadow: 0 1px 2px rgba(0,0,0,0.85);
            font-size: 0.85em;
        }
        .desktop-stack-count {
            background-color: alpha(black, 0.55);
            color: white;
            border-radius: 99px;
            padding: 1px 7px;
            font-size: 0.75em;
        }
        popover.desktop-stack > contents {
            background: @workspace_panel_bg;
            color: @workspace_panel_fg;
            border-radius: 14px;
            padding: 10px;
            border: 1px solid rgba(255,255,255,0.09);
            box-shadow: 0 6px 20px rgba(0,0,0,0.14);
        }
        popover.desktop-stack > arrow {
            background: @workspace_panel_bg;
            border-color: rgba(255,255,255,0.09);
        }
        /* The keyboard focus ring is GTK's outline on the FlowBoxChild. With
           no padding and the tile's radius it traces the hover pill. */
        popover.desktop-stack flowboxchild {
            color: inherit;
            background: transparent;
            padding: 0;
            border-radius: 12px;
        }
        popover.desktop-stack .desktop-icon label,
        popover.desktop-stack .desktop-icon label:backdrop {
            color: inherit;
            text-shadow: none;
        }
        popover.desktop-stack .desktop-icon:hover { background-color: alpha(currentColor, 0.12); }
        popover.desktop-stack flowboxchild:focus-visible > .desktop-icon {
            background-color: alpha(currentColor, 0.2);
        }
    `);
    Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    display._workspaceDesktopIconsCss = css;
}

// One clickable icon tile. Double-click opens (single-click is selection-free by
// design — no marquee/selection model in v1); right-click a context menu. The
// click gesture CLAIMS its press so the surface-wide desktop menu (an ancestor
// gesture) doesn't also fire on icon clicks.
function makeTile(entry, { onTrash }) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4, width_request: 88 });
    box.add_css_class('desktop-icon');
    const img = entry.icon ? Gtk.Image.new_from_gicon(entry.icon) : Gtk.Image.new_from_icon_name('text-x-generic');
    img.set_pixel_size(48);
    const label = new Gtk.Label({
        label: entry.label,
        justify: Gtk.Justification.CENTER,
        wrap: true,
        wrap_mode: Pango.WrapMode.WORD_CHAR,
        lines: 2,
        ellipsize: Pango.EllipsizeMode.END,
        max_width_chars: 12,
    });
    box.append(img);
    box.append(label);
    box.set_tooltip_text(wrapTip(entry.label));

    const click = new Gtk.GestureClick({ button: Gdk.BUTTON_PRIMARY });
    click.connect('pressed', (g, nPress) => {
        // Claim ONLY on activation (double-click): a blanket claim on every
        // press starved the tile's GestureDrag of the sequence — the reason
        // icons "couldn't be dragged". Single presses stay unclaimed so the
        // drag can take over past its slop.
        if (nPress === 2) {
            g.set_state(Gtk.EventSequenceState.CLAIMED);
            launchEntry(entry);
        }
    });
    box.add_controller(click);

    const menu = new Gtk.GestureClick({ button: Gdk.BUTTON_SECONDARY });
    menu.connect('pressed', (g, _n, x, y) => {
        g.set_state(Gtk.EventSequenceState.CLAIMED);
        const pop = ensurePopover(box, () => {
            const p = new Gtk.Popover({ has_arrow: false });
            const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
            const item = (text, cb) => {
                const b = new Gtk.Button({ label: text });
                b.add_css_class('flat');
                b.get_first_child()?.set_halign?.(Gtk.Align.START);
                b.connect('clicked', () => { p.popdown(); cb(); });
                list.append(b);
                return b;
            };
            item(entry.isDir ? 'Open folder' : 'Open', () => launchEntry(entry));
            // Shown only with a dock on some bar to show the pin. The menu is
            // built once, so whether it shows and its label are set each time
            // it opens (see below): a bar change does not rebuild the icons.
            const pin = dockPinFor(entry);
            if (pin) {
                box._dockPin = pin;
                box._dockPinButton = item('Pin to dock', () => {
                    const file = pinsPath();
                    // What the button said, also when the dock changed since.
                    if (box._dockPinned) removePin(file, pin);
                    else addPins(file, [pin]);
                });
            }
            item('Move to trash', () => {
                try {
                    Gio.File.new_for_path(entry.path).trash(null);
                } catch (e) {
                    logError(e, `workspace-wallpaper: could not trash ${entry.path}`);
                }
                onTrash?.();
            });
            p.set_child(list);
            return p;
        });
        if (box._dockPinButton) {
            // One small config read per menu open.
            const show = dockConfigured();
            box._dockPinButton.set_visible(show);
            if (show) {
                box._dockPinned = isPinned(pinsPath(), box._dockPin);
                box._dockPinButton.set_label(box._dockPinned ? 'Unpin from dock' : 'Pin to dock');
                box._dockPinButton.get_first_child()?.set_halign?.(Gtk.Align.START);
            }
        }
        pop.set_pointing_to(new Gdk.Rectangle({ x, y, width: 1, height: 1 }));
        pop.popup();
    });
    box.add_controller(menu);
    return box;
}

// A stack tile: the category icon over a fanned-pile backdrop plus a count
// badge; clicking opens a popover grid of the stack's files.
const STACK_ICONS = {
    Folders: 'folder', Images: 'image-x-generic', Documents: 'x-office-document',
    Videos: 'video-x-generic', Music: 'audio-x-generic', Archives: 'package-x-generic',
    Apps: 'application-x-executable', Other: 'text-x-generic',
};

// How tall a Stack popover may be. The compositor keeps desktop popovers out
// of the bars' exclusive zones (and 12 px off them when that fits), and flips
// a popover above its tile only when the whole popover fits there. So before
// each popup the grid is cut to fit the side of the tile with more room. The
// Core does not tell clients the work area, so the room is the screen height
// less STACK_EDGE_RESERVE on each edge: a bar or dock of up to 64 px plus the
// 12 px gap. A reserve larger than the real bar only costs part of a row; a
// smaller one would let the popover overflow and shrink below the tile.
const STACK_EDGE_RESERVE = 64 + 12;
const STACK_MAX_CONTENT = 420; // the grid's height when the screen has room
const STACK_MIN_ROWS = 2; // never shorter than this many rows of tiles
// The popover around the grid: 2 x 10 px padding, 2 x 1 px border and the
// arrow make 34 px in GTK 4.24, plus a little slack. A constant, because an
// unrealized popover measures 0 before its first popup.
const STACK_CHROME = 40;

// Natural height of a widget at its natural width, or `fallback`.
function naturalHeight(widget, fallback) {
    try {
        const [, nat] = widget.measure(Gtk.Orientation.VERTICAL, -1);
        return nat > 0 ? nat : fallback;
    } catch (e) {
        return fallback;
    }
}

// The most the grid may take for a tile at `top`..`bottom` (logical px,
// output-local) on a `screenH` tall output. A smaller grid than this keeps its
// own height: the scrolled window only caps it.
function stackContentHeight({ top, bottom, screenH, chrome, rowH, rowSpacing }) {
    const above = top - STACK_EDGE_RESERVE;
    const below = screenH - bottom - STACK_EDGE_RESERVE;
    const room = Math.max(above, below) - chrome;
    const min = STACK_MIN_ROWS * rowH + (STACK_MIN_ROWS - 1) * rowSpacing;
    return Math.round(Math.max(min, Math.min(STACK_MAX_CONTENT, room)));
}

// Size the Stack popover's grid so the whole popover fits above or below its
// tile, whichever has more room, and GTK's own flip puts it there.
function fitStackPopover(anchor, pop) {
    const root = anchor.get_root();
    const scroll = pop._stackScroll;
    const flow = pop._stackFlow;
    if (!root || !scroll || !flow) return;
    const [ok, bounds] = anchor.compute_bounds(root);
    if (!ok) return;
    const first = flow.get_child_at_index(0);
    const rowH = first ? naturalHeight(first, 96) : 96;
    const h = stackContentHeight({
        top: bounds.get_y(),
        bottom: bounds.get_y() + bounds.get_height(),
        screenH: root.get_height(),
        chrome: STACK_CHROME,
        rowH,
        rowSpacing: flow.get_row_spacing(),
    });
    scroll.set_max_content_height(h);
}

function makeStackTile(kind, entries, tileOpts) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4, width_request: 88 });
    box.add_css_class('desktop-icon');
    // The fan: two offset ghost copies behind the front icon, drawn with plain
    // opacity — cheap, and reads as a pile at 48px.
    const pile = new Gtk.Overlay();
    const back2 = Gtk.Image.new_from_icon_name(STACK_ICONS[kind] || 'text-x-generic');
    back2.set_pixel_size(48);
    back2.set_opacity(0.25);
    back2.set_margin_start(10);
    back2.set_margin_bottom(8);
    const back1 = Gtk.Image.new_from_icon_name(STACK_ICONS[kind] || 'text-x-generic');
    back1.set_pixel_size(48);
    back1.set_opacity(0.5);
    back1.set_margin_start(5);
    back1.set_margin_bottom(4);
    const front = Gtk.Image.new_from_icon_name(STACK_ICONS[kind] || 'text-x-generic');
    front.set_pixel_size(48);
    pile.set_child(back2);
    pile.add_overlay(back1);
    pile.add_overlay(front);
    const count = new Gtk.Label({ label: `${entries.length}` });
    count.add_css_class('desktop-stack-count');
    count.set_halign(Gtk.Align.END);
    count.set_valign(Gtk.Align.START);
    pile.add_overlay(count);
    const label = new Gtk.Label({ label: kind, justify: Gtk.Justification.CENTER });
    box.append(pile);
    box.append(label);
    box.set_tooltip_text(`${kind} · ${entries.length} item${entries.length === 1 ? '' : 's'}`);

    const click = new Gtk.GestureClick({ button: Gdk.BUTTON_PRIMARY });
    click.connect('released', (g) => {
        // On RELEASE, not press (and without claiming): claiming on press
        // starved the stack's GestureDrag. A drag that started claims the
        // sequence itself, which cancels this gesture before release fires.
        // entries are a rebuild-time snapshot, so the cached popover's content
        // stays valid for this tile's lifetime (a folder change rebuilds the
        // whole grid, tiles included).
        const pop = ensurePopover(box, () => {
            const p = new Gtk.Popover({ has_arrow: true });
            p.add_css_class('desktop-stack');
            const flow = new Gtk.FlowBox({
                selection_mode: Gtk.SelectionMode.NONE,
                max_children_per_line: 4,
                column_spacing: 4,
                row_spacing: 4,
            });
            for (const e of entries) flow.append(makeTile(e, tileOpts));
            const scroll = new Gtk.ScrolledWindow({
                hscrollbar_policy: Gtk.PolicyType.NEVER,
                max_content_height: STACK_MAX_CONTENT,
                propagate_natural_height: true,
                propagate_natural_width: true,
            });
            scroll.set_child(flow);
            p.set_child(scroll);
            p._stackScroll = scroll;
            p._stackFlow = flow;
            return p;
        });
        fitStackPopover(box, pop);
        pop.popup();
    });
    box.add_controller(click);
    return box;
}

// Attach the icons layer to a wallpaper overlay. Returns `{ widget, teardown }`
// so the caller can re-raise the widget above later content swaps and stop
// listeners and monitors during surface teardown.
export function attachDesktopIcons(overlay, { stacks = false } = {}) {
    installIconsCss();
    const dir = desktopDir();

    // A SLOT GRID on a Gtk.Fixed (not an auto-flowing box): every tile —
    // files, folders, stacks — is draggable, snaps to the nearest free slot on
    // release, and its position persists in desktop-layout.json (state dir),
    // keyed by file path (or `stack:<Kind>`). Unplaced items flow column-first
    // into free slots, classic desktop style. The top margin clears the bar:
    // the wallpaper surface spans the FULL output (background layer).
    const SLOT_W = 100;
    const SLOT_H = 100;
    const ORIGIN_X = 16;
    const ORIGIN_Y = 48;
    const layoutPath = GLib.build_filenamev([
        GLib.get_user_state_dir(), 'workspace', 'desktop-layout.json']);
    const MAX_SLOT = 4096; // absurd upper bound; a real desktop is far smaller
    const loadLayout = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(layoutPath);
            if (ok) {
                const raw = JSON.parse(new TextDecoder().decode(bytes));
                if (raw && typeof raw === 'object') {
                    // Keep only well-formed { c, r } entries with finite,
                    // in-range integer coords — a null or garbage value would
                    // crash the first rebuild and loop the supervised wallpaper.
                    const clean = {};
                    for (const [k, v] of Object.entries(raw)) {
                        if (v && typeof v === 'object'
                            && Number.isInteger(v.c) && Number.isInteger(v.r)
                            && v.c >= 0 && v.c < MAX_SLOT && v.r >= 0 && v.r < MAX_SLOT) {
                            clean[k] = { c: v.c, r: v.r };
                        }
                    }
                    return clean;
                }
            }
        } catch (e) { /* first run / corrupt → empty */ }
        return {};
    };
    let layout = loadLayout(); // key -> { c, r }
    const saveLayout = () => {
        try {
            GLib.mkdir_with_parents(GLib.path_get_dirname(layoutPath), 0o755);
            GLib.file_set_contents(layoutPath, `${JSON.stringify(layout, null, 2)}\n`);
        } catch (e) {
            logError(e, 'workspace-wallpaper: could not write desktop-layout.json');
        }
    };

    const fixed = new Gtk.Fixed({ hexpand: true, vexpand: true });

    const slotXY = (c, r) => [ORIGIN_X + c * SLOT_W, ORIGIN_Y + r * SLOT_H];
    const rowsAvail = () => {
        // Pre-allocation the widget reports height 0 (or less than the origin),
        // which must fall back to a sane column height — not one row, which
        // would flow everything horizontally across the top.
        const h = fixed.get_height();
        if (h <= ORIGIN_Y + SLOT_H) return 12;
        return Math.max(1, Math.floor((h - ORIGIN_Y) / SLOT_H));
    };
    const nearestSlot = (x, y) => [
        Math.max(0, Math.round((x - ORIGIN_X) / SLOT_W)),
        Math.max(0, Math.round((y - ORIGIN_Y) / SLOT_H)),
    ];

    let disposed = false;
    let rebuildQueued = 0;
    const queueRebuild = () => {
        if (disposed) return;
        if (rebuildQueued) GLib.source_remove(rebuildQueued);
        rebuildQueued = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 300, () => {
            if (disposed) {
                rebuildQueued = 0;
                return GLib.SOURCE_REMOVE;
            }
            if (dragLive) {
                return GLib.SOURCE_CONTINUE; // a rebuild would destroy the
                // dragged tile under its own live gesture — wait it out
            }
            rebuildQueued = 0;
            rebuild();
            return GLib.SOURCE_REMOVE;
        });
    };

    // Dragging: ONE GestureDrag on the stationary Fixed container, with the
    // pressed tile found by hit-test at drag-begin. The gesture must NOT live
    // on the tile itself: drag-update offsets are measured in the attached
    // widget's coordinate space, and moving the tile moves that space under
    // the pointer — the math then converges on HALF the mouse displacement
    // and the tile flickers between the two (live-VM finding). The Fixed
    // never moves, so offsets measured here are stable.
    const occupied = () => {
        const used = new Set();
        for (const k of Object.keys(layout)) used.add(`${layout[k].c}:${layout[k].r}`);
        return used;
    };
    let dragLive = false; // rebuilds defer while a tile is mid-drag
    const dragTiles = []; // { w, key } for the begin-time hit-test
    {
        const drag = new Gtk.GestureDrag({ button: Gdk.BUTTON_PRIMARY });
        let target = null; // { w, key }
        let startX = 0;
        let startY = 0;
        let dragging = false;
        drag.connect('drag-begin', (g, sx, sy) => {
            target = null;
            dragging = false;
            // Hit-test the pressed SLOT cell: tiles sit at their slot origin,
            // so a press within the slot rect of a placed tile targets it.
            for (const t of dragTiles) {
                const x = t.w._slotX ?? -1e9;
                const y = t.w._slotY ?? -1e9;
                if (sx >= x && sx < x + SLOT_W && sy >= y && sy < y + SLOT_H) {
                    target = t;
                    startX = x;
                    startY = y;
                    break;
                }
            }
        });
        drag.connect('drag-update', (g, dx, dy) => {
            if (!target) return;
            if (!dragging && (Math.abs(dx) + Math.abs(dy)) > 6) {
                dragging = true;
                dragLive = true;
                g.set_state(Gtk.EventSequenceState.CLAIMED);
                closeDesktopPopovers();
            }
            if (dragging) fixed.move(target.w, startX + dx, startY + dy);
        });
        drag.connect('drag-end', (g, dx, dy) => {
            if (!target || !dragging) return;
            const { w, key } = target;
            target = null;
            dragLive = false;
            let [c, r] = nearestSlot(startX + dx, startY + dy);
            // Bounce off an occupied slot to the nearest free one below/right.
            const used = occupied();
            delete layout[key]; // our old slot frees up for ourselves
            const usedNow = occupied();
            const maxR = rowsAvail();
            let guard = 0;
            // Columns extend without bound, so a free slot always exists; the
            // guard is a pure infinite-loop backstop far past any real desktop.
            while (usedNow.has(`${c}:${r}`) && guard < 4096) {
                r += 1;
                if (r >= maxR) { r = 0; c += 1; }
                guard += 1;
            }
            void used;
            layout[key] = { c, r };
            saveLayout();
            const [x, y] = slotXY(c, r);
            fixed.move(w, x, y);
            w._slotX = x;
            w._slotY = y;
        });
        fixed.add_controller(drag);
    }
    const makeDraggable = (w, key) => dragTiles.push({ w, key });

    const place = (w, key, freeCursor) => {
        let pos = layout[key];
        if (!pos) {
            // Flow into the first free slot, column-first.
            const used = occupied();
            const maxR = rowsAvail();
            let { c, r } = freeCursor;
            while (used.has(`${c}:${r}`)) {
                r += 1;
                if (r >= maxR) { r = 0; c += 1; }
            }
            pos = { c, r };
            layout[key] = pos; // remembered, but only SAVED on an explicit drag
            freeCursor.c = c;
            freeCursor.r = r + 1 >= maxR ? 0 : r + 1;
            if (r + 1 >= maxR) freeCursor.c = c + 1;
        }
        const [x, y] = slotXY(pos.c, pos.r);
        fixed.put(w, x, y);
        w._slotX = x;
        w._slotY = y;
        makeDraggable(w, key);
    };

    const rebuild = () => {
        // Tiles about to be removed may own an OPEN popover (menu, stack grid)
        // — pop them down first so the removal doesn't yank a live grab.
        closeDesktopPopovers();
        let child = fixed.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            fixed.remove(child);
            child = next;
        }
        // The removed tiles are gone — drop their drag hit-test entries too, or
        // the array grows every rebuild and drag-begin can target stale widgets.
        dragTiles.length = 0;
        // TWO PASSES: plan (collect the keys this mode will show), THEN prune the
        // layout, THEN place. Pruning must come before placement — place() flows
        // new tiles around occupied() slots, and obsolete keys from the OTHER
        // display mode (file paths vs stack:* after a stacks toggle) would read
        // as ghost occupancy and displace live tiles (bot review on #152). The
        // prune also drops positions of files that no longer exist, so the
        // layout file can't grow forever.
        const entries = listDesktop(dir);
        const tileOpts = { onTrash: () => queueRebuild() };
        const plan = []; // [{ key, make }] in visual order
        if (stacks) {
            // Folders stay individual (macOS semantics); loose files group by kind.
            const groups = new Map();
            for (const e of entries) {
                const kind = kindOf(e);
                if (!groups.has(kind)) groups.set(kind, []);
                groups.get(kind).push(e);
            }
            for (const kind of STACK_ORDER) {
                const g = groups.get(kind);
                if (!g || g.length === 0) continue;
                if (kind === 'Folders') {
                    for (const e of g) plan.push({ key: e.path, make: () => makeTile(e, tileOpts) });
                } else if (g.length === 1) {
                    const e = g[0]; // a "stack" of one is just the file
                    plan.push({ key: e.path, make: () => makeTile(e, tileOpts) });
                } else {
                    plan.push({ key: `stack:${kind}`, make: () => makeStackTile(kind, g, tileOpts) });
                }
            }
        } else {
            for (const e of entries) plan.push({ key: e.path, make: () => makeTile(e, tileOpts) });
        }
        const liveKeys = new Set(plan.map((p) => p.key));
        let pruned = false;
        for (const k of Object.keys(layout)) {
            if (!liveKeys.has(k)) {
                delete layout[k];
                pruned = true;
            }
        }
        if (pruned) saveLayout();
        const freeCursor = { c: 0, r: 0 };
        for (const p of plan) place(p.make(), p.key, freeCursor);
    };

    let monitor = null;
    let monitorHandler = 0;
    const stopAccent = onAccentChange(() => queueRebuild());
    try {
        monitor = Gio.File.new_for_path(dir).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
        monitorHandler = monitor.connect('changed', () => queueRebuild());
    } catch (e) {
        logError(e, 'workspace-wallpaper: could not watch the Desktop folder (icons will not live-update)');
    }
    const teardown = () => {
        if (disposed) return;
        disposed = true;
        stopAccent();
        if (rebuildQueued) GLib.source_remove(rebuildQueued);
        rebuildQueued = 0;
        if (monitor) {
            // Disconnect BEFORE cancel: the handler closure holds the widget, and
            // a cancelled-but-connected monitor would keep both alive until the
            // GObject finalizes.
            if (monitorHandler) monitor.disconnect(monitorHandler);
            monitor.cancel();
        }
        monitor = null;
        monitorHandler = 0;
    };
    fixed.connect('destroy', teardown);

    // Build IMMEDIATELY (the 12-row fallback keeps columns sane), then re-lay
    // once allocated so the real height decides the row count — icons appear
    // with the wallpaper instead of 300ms after it.
    rebuild();
    fixed.connect('map', () => queueRebuild());
    overlay.add_overlay(fixed);
    return { widget: fixed, teardown };
}
