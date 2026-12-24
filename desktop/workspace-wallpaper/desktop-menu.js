// Desktop context menu — right-click the wallpaper for normal desktop actions. The clipboard
// + terminal items are placeholders for now; "Edit Wallpaper…" launches the wallpaper
// settings GUI. workspace-core routes pointer input to the BACKGROUND layer, so the wallpaper
// surface receives the right-click directly.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';

import { spawnArgvOnCore } from '../workspace-launcher/apps.js';
import { labOn } from '../workspace-settings/lib/labs.js';
import { resolveConfigPath } from '../workspace-theme/config-path.js';
import { desktopEmpty } from '../workspace-widgets/lib/store.js';

// How close to a screen edge (px) a right-click must land for the menu to offer
// creating a bar on that edge.
const EDGE_ZONE = 64;

// Room (logical px) the fit test keeps free at the top and bottom of the screen.
// The wallpaper spans the whole output and cannot see the bars' exclusive zones,
// so this covers a typical bar or dock plus the gap workspace-core keeps between a
// popup and the bars. Guessing high only means the menu opens beside the cursor
// a little more often.
export const BAR_ROOM = 96;

// Where the menu opens for a click at height `y` on a surface `areaHeight` px
// tall, given the menu's height. BOTTOM is the usual case: below the click, and
// the compositor flips it above when only that fits. When it fits neither way,
// it opens to the RIGHT of the cursor with its top at the click. GTK then lets
// the compositor slide it up or down into the free area (SLIDE_Y) and flip it to
// the left near the right edge (FLIP_X). The menu never covers the pointer, so
// the press-drag-release below cannot pick an item without a real move.
export function menuPosition(y, menuHeight, areaHeight) {
    if (!(menuHeight > 0) || !(areaHeight > 0)) return Gtk.PositionType.BOTTOM;
    const fitsBelow = y + menuHeight + BAR_ROOM <= areaHeight;
    const fitsAbove = y - menuHeight - BAR_ROOM >= 0;
    return fitsBelow || fitsAbove ? Gtk.PositionType.BOTTOM : Gtk.PositionType.RIGHT;
}

// Attach a right-click menu to a wallpaper surface widget. `settingsPath` is the absolute
// path to settings.js (launched detached for "Edit Wallpaper…"); null disables that item.
// `onNewBar(edge)` (optional) appends a new bar to the shell config — the menu offers it
// when the click lands within EDGE_ZONE of a screen edge ("New bar here").
export function attachDesktopMenu(widget, settingsPath, onNewBar = null, onEditMode = null) {
    // valign START only matters for the side placement (menuPosition): it puts
    // the menu's top level with the click instead of centring it there.
    const popover = new Gtk.Popover({ has_arrow: false, valign: Gtk.Align.START });
    popover.set_parent(widget);

    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 2,
        margin_top: 4,
        margin_bottom: 4,
        margin_start: 4,
        margin_end: 4,
    });

    // Press-drag-release: the menu opens on the right button's press, and letting
    // the button go over an item picks it, the way a context menu does. Each item
    // reports the pointer entering it; the release that ends the press then fires
    // the hovered item as if clicked.
    let hovered = null;
    const item = (label, { enabled = true, onClick = null } = {}) => {
        const btn = new Gtk.Button({ label, has_frame: false });
        btn.get_child().set_halign(Gtk.Align.START);
        btn.set_sensitive(enabled);
        if (onClick) {
            btn.connect('clicked', () => {
                popover.popdown();
                onClick();
            });
        }
        const motion = new Gtk.EventControllerMotion();
        motion.connect('enter', () => { hovered = btn; });
        motion.connect('leave', () => { if (hovered === btn) hovered = null; });
        btn.add_controller(motion);
        return btn;
    };
    const sep = () => new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });

    // Everything this menu opens starts through spawnArgvOnCore, not a plain
    // subprocess: that would put it in the wallpaper's cgroup, where a wallpaper
    // restart kills it, and hand it our gtk4-layer-shell LD_PRELOAD. The helper
    // strips the preload and starts it in app.slice under a systemd session,
    // or in a session of its own (setsid) without one.
    // Shell components that need layer-shell (the settings app) preload it in
    // their own run script.
    //
    // "New window": a placeholder toplevel the layout places like any window,
    // showing common apps; picking one puts that app where the placeholder is.
    // The placeholder component, installed beside this one; the item is greyed
    // out when it is not there, rather than failing on the click.
    const placeholderScript = (() => {
        const root = GLib.getenv('WORKSPACE_ROOT');
        return root
            ? GLib.build_filenamev([root, 'workspace-placeholder', 'run-placeholder.sh'])
            : GLib.build_filenamev([
                GLib.path_get_dirname(settingsPath || ''),
                '..', 'workspace-placeholder', 'run-placeholder.sh',
            ]);
    })();
    box.append(item('New window', {
        enabled: GLib.file_test(placeholderScript, GLib.FileTest.IS_EXECUTABLE),
        onClick: () => {
            try {
                spawnArgvOnCore([placeholderScript], 'desktop menu: New Window');
            } catch (e) {
                logError(e, 'workspace-wallpaper: could not open a New window placeholder');
            }
        },
    }));
    box.append(sep());
    // Placeholders (disabled) until backed by real clipboard / spawn logic.
    box.append(item('Copy', { enabled: false }));
    box.append(item('Cut', { enabled: false }));
    box.append(item('Paste', { enabled: false }));
    box.append(sep());
    const term = ['ptyxis', 'kgx', 'gnome-terminal', 'foot', 'konsole', 'alacritty', 'xterm']
        .find((bin) => GLib.find_program_in_path(bin) !== null);
    box.append(item('New terminal', {
        enabled: !!term,
        onClick: () => {
            try {
                spawnArgvOnCore([term], 'desktop menu: New Terminal');
            } catch (e) {
                logError(e, 'workspace-wallpaper: terminal spawn failed');
            }
        },
    }));
    box.append(sep());
    if (onEditMode) {
        box.append(item('Edit desktop layout', {
            onClick: () => onEditMode(),
        }));
        box.append(sep());
    }
    // The REAL settings app, not the legacy mini-editor (live finding). Started
    // outside our cgroup, so it isn't tied to the wallpaper's lifecycle (the
    // wallpaper respawns on config reload).
    const openSettings = (page, label) => {
        try {
            const root = GLib.getenv('WORKSPACE_ROOT');
            const script = root
                ? GLib.build_filenamev([root, 'workspace-settings', 'run-settings.sh'])
                : GLib.build_filenamev([
                    GLib.path_get_dirname(settingsPath || ''),
                    '..', 'workspace-settings', 'run-settings.sh',
                ]);
            spawnArgvOnCore([script, page], `desktop menu: ${label}`);
        } catch (e) {
            logError(e, 'workspace-wallpaper: could not launch Settings');
        }
    };
    const addWidget = item('Add widget…', { onClick: () => openSettings('widgets', 'Add widget') });
    box.append(addWidget);
    // Widgets are in Settings > Labs, so the menu looks again each time it opens.
    const showAddWidget = () => {
        let doc = null;
        try { doc = JSON.parse(new TextDecoder().decode(GLib.file_get_contents(resolveConfigPath())[1])); } catch (e) { /* none */ }
        addWidget.visible = labOn(doc ?? {}, 'widgets', !desktopEmpty());
    };
    box.append(item('Change wallpaper…', { onClick: () => openSettings('appearance', 'Change wallpaper') }));

    // "New bar on <edge>" — present only when the click lands near an edge; rebuilt
    // per open (the label names the edge under the cursor). The wallpaper fills the
    // output, so widget coordinates ARE screen coordinates.
    let newBarSep = null;
    let newBarBtn = null;
    if (onNewBar) {
        newBarSep = sep();
        newBarBtn = item('New bar here', {});
        box.append(newBarSep);
        box.append(newBarBtn);
    }
    const edgeAt = (x, y) => {
        const w = widget.get_width();
        const h = widget.get_height();
        if (w <= 0 || h <= 0) return null;
        // Nearest edge wins inside a corner overlap.
        const d = [
            ['left', x],
            ['right', w - x],
            ['top', y],
            ['bottom', h - y],
        ].sort((a, b) => a[1] - b[1])[0];
        return d[1] <= EDGE_ZONE ? d[0] : null;
    };

    popover.set_child(box);
    popover.connect('closed', () => { hovered = null; });

    const click = new Gtk.GestureClick({ button: 3 }); // secondary
    let clickEdge = null;
    if (newBarBtn) {
        newBarBtn.connect('clicked', () => {
            popover.popdown();
            if (clickEdge) onNewBar(clickEdge);
        });
    }
    // The release of the opening press arrives here, on the wallpaper, because the
    // press started here: GTK keeps the implicit grab on the pressing widget. An
    // item the pointer is over at that moment is picked, as a context menu does.
    click.connect('released', () => {
        if (hovered && hovered.get_sensitive()) {
            const target = hovered;
            hovered = null;
            target.activate();
        }
    });
    click.connect('pressed', (_gesture, _nPress, x, y) => {
        clickEdge = onNewBar ? edgeAt(x, y) : null;
        if (newBarBtn) {
            newBarSep.set_visible(!!clickEdge);
            newBarBtn.set_visible(!!clickEdge);
            if (clickEdge) newBarBtn.set_label(`New bar on the ${clickEdge}`);
        }
        showAddWidget();
        // The box, not the popover: GTK measures a hidden widget as 0 px. Measured
        // after the items that come and go, so it is the height this open shows.
        // The popover's own padding and border add a few px that BAR_ROOM covers.
        const [, menuHeight] = box.measure(Gtk.Orientation.VERTICAL, -1);
        popover.set_position(menuPosition(y, menuHeight, widget.get_height()));
        popover.set_pointing_to(new Gdk.Rectangle({ x, y, width: 1, height: 1 }));
        popover.popup();
    });
    widget.add_controller(click);

    return popover;
}
