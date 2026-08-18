// Desktop icons — the contents of ~/Desktop rendered on the wallpaper surface,
// with optional macOS-style STACKS (files auto-grouped by kind; folders stay
// individual). Lives entirely in the-wallpaper process: the background layer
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
export function desktopDir() {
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
    try {
        const en = Gio.File.new_for_path(dir).enumerate_children(
            'standard::name,standard::display-name,standard::type,standard::icon,standard::is-hidden',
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
                // new_from_filename returns null for unparseable files (no throw).
                const app = Gio.DesktopAppInfo.new_from_filename(path);
                if (app) {
                    entry.appInfo = app;
                    entry.label = app.get_display_name() || entry.label;
                    entry.icon = app.get_icon() || entry.icon;
                }
            }
            out.push(entry);
        }
        en.close(null);
    } catch (e) {
        logError(e, 'the-wallpaper: could not read the Desktop folder');
    }
    // Folders first, then files, each alphabetical — the classic arrangement.
    out.sort((a, b) => (a.isDir === b.isDir ? a.label.localeCompare(b.label) : a.isDir ? -1 : 1));
    return out;
}

function launchEntry(entry) {
    try {
        if (entry.appInfo) {
            entry.appInfo.launch([], null);
            return;
        }
        Gio.AppInfo.launch_default_for_uri(Gio.File.new_for_path(entry.path).get_uri(), null);
    } catch (e) {
        logError(e, `the-wallpaper: could not open ${entry.path}`);
    }
}

// Icon-grid label + hover CSS. White text with a soft dark shadow reads on any
// wallpaper (GNOME's desktop-icons do the same); the hover pill matches both
// themes. One provider per display (idempotent across rebuilds).
function installIconsCss() {
    const display = Gdk.Display.get_default();
    if (!display || display._theshellDesktopIconsCss) return;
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
        popover.desktop-stack > contents { padding: 10px; }
    `);
    Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    display._theshellDesktopIconsCss = css;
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
    box.set_tooltip_text(entry.label);

    const click = new Gtk.GestureClick({ button: Gdk.BUTTON_PRIMARY });
    click.connect('pressed', (g, nPress) => {
        g.set_state(Gtk.EventSequenceState.CLAIMED);
        if (nPress === 2) launchEntry(entry);
    });
    box.add_controller(click);

    const menu = new Gtk.GestureClick({ button: Gdk.BUTTON_SECONDARY });
    menu.connect('pressed', (g, _n, x, y) => {
        g.set_state(Gtk.EventSequenceState.CLAIMED);
        const pop = new Gtk.Popover({ has_arrow: false });
        pop.set_parent(box);
        pop.set_pointing_to(new Gdk.Rectangle({ x, y, width: 1, height: 1 }));
        const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        const item = (text, cb) => {
            const b = new Gtk.Button({ label: text });
            b.add_css_class('flat');
            b.get_first_child()?.set_halign?.(Gtk.Align.START);
            b.connect('clicked', () => { pop.popdown(); cb(); });
            list.append(b);
        };
        item(entry.isDir ? 'Open Folder' : 'Open', () => launchEntry(entry));
        item('Move to Trash', () => {
            try {
                Gio.File.new_for_path(entry.path).trash(null);
            } catch (e) {
                logError(e, `the-wallpaper: could not trash ${entry.path}`);
            }
            onTrash?.();
        });
        pop.set_child(list);
        // Popover teardown: unparent once closed, or rebuilds leak a widget per menu.
        pop.connect('closed', () => GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            pop.unparent();
            return GLib.SOURCE_REMOVE;
        }));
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
    box.set_tooltip_text(`${kind} — ${entries.length} item${entries.length === 1 ? '' : 's'}`);

    const click = new Gtk.GestureClick({ button: Gdk.BUTTON_PRIMARY });
    click.connect('pressed', (g) => {
        g.set_state(Gtk.EventSequenceState.CLAIMED);
        const pop = new Gtk.Popover({ has_arrow: true });
        pop.add_css_class('desktop-stack');
        pop.set_parent(box);
        const flow = new Gtk.FlowBox({
            selection_mode: Gtk.SelectionMode.NONE,
            max_children_per_line: 4,
            column_spacing: 4,
            row_spacing: 4,
        });
        for (const e of entries) flow.append(makeTile(e, tileOpts));
        const scroll = new Gtk.ScrolledWindow({
            hscrollbar_policy: Gtk.PolicyType.NEVER,
            max_content_height: 420,
            propagate_natural_height: true,
            propagate_natural_width: true,
        });
        scroll.set_child(flow);
        pop.set_child(scroll);
        pop.connect('closed', () => GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            pop.unparent();
            return GLib.SOURCE_REMOVE;
        }));
        pop.popup();
    });
    box.add_controller(click);
    return box;
}

// Attach the icons layer to a wallpaper overlay. Returns the grid widget so the
// caller can re-raise it above later content swaps; the file monitor's lifetime
// is tied to the widget's destroy, and a config change restarts the daemon.
export function attachDesktopIcons(overlay, { stacks = false } = {}) {
    installIconsCss();
    const dir = desktopDir();

    // Column-first fill (classic desktop): a VERTICAL FlowBox wraps into a new
    // column when it runs out of height — which means it must be GIVEN the
    // full height (valign FILL + vexpand), not its natural size, or it never
    // wraps and lays one endless line. Overflow beyond the screen is clipped
    // by design (v1 has no pagination — a Desktop with hundreds of loose files
    // wants Stacks anyway, which is exactly the toggle sitting next to this
    // one). The top margin clears the bar: the wallpaper surface spans the
    // FULL output (background layer, exclusive -1), so y=0 is under it.
    const flow = new Gtk.FlowBox({
        selection_mode: Gtk.SelectionMode.NONE,
        halign: Gtk.Align.START,
        valign: Gtk.Align.FILL,
        vexpand: true,
        max_children_per_line: 50,
        column_spacing: 2,
        row_spacing: 2,
        margin_top: 48,
        margin_start: 16,
        margin_bottom: 16,
    });
    flow.set_orientation(Gtk.Orientation.VERTICAL);

    let rebuildQueued = 0;
    const rebuild = () => {
        let child = flow.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            flow.remove(child);
            child = next;
        }
        const entries = listDesktop(dir);
        const tileOpts = { onTrash: () => queueRebuild() }; // trash → refresh now, not at the monitor's leisure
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
                    for (const e of g) flow.append(makeTile(e, tileOpts));
                } else if (g.length === 1) {
                    flow.append(makeTile(g[0], tileOpts)); // a "stack" of one is just the file
                } else {
                    flow.append(makeStackTile(kind, g, tileOpts));
                }
            }
        } else {
            for (const e of entries) flow.append(makeTile(e, tileOpts));
        }
    };
    const queueRebuild = () => {
        if (rebuildQueued) GLib.source_remove(rebuildQueued);
        rebuildQueued = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 300, () => {
            rebuildQueued = 0;
            rebuild();
            return GLib.SOURCE_REMOVE;
        });
    };

    let monitor = null;
    try {
        monitor = Gio.File.new_for_path(dir).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
        monitor.connect('changed', () => queueRebuild());
    } catch (e) {
        logError(e, 'the-wallpaper: could not watch the Desktop folder (icons will not live-update)');
    }
    flow.connect('destroy', () => {
        if (rebuildQueued) GLib.source_remove(rebuildQueued);
        rebuildQueued = 0;
        if (monitor) monitor.cancel();
        monitor = null;
    });

    rebuild();
    overlay.add_overlay(flow);
    return flow;
}
