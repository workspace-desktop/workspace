// Desktop context menu — right-click the wallpaper for normal desktop actions. The clipboard
// + terminal items are placeholders for now; "Edit Wallpaper…" launches the wallpaper
// settings GUI. The-core routes pointer input to the BACKGROUND layer, so the wallpaper
// surface receives the right-click directly.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';

// Attach a right-click menu to a wallpaper surface widget. `settingsPath` is the absolute
// path to settings.js (launched detached for "Edit Wallpaper…"); null disables that item.
export function attachDesktopMenu(widget, settingsPath) {
    const popover = new Gtk.Popover({ has_arrow: false });
    popover.set_parent(widget);

    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 2,
        margin_top: 4,
        margin_bottom: 4,
        margin_start: 4,
        margin_end: 4,
    });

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
        return btn;
    };
    const sep = () => new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });

    // Placeholders (disabled) until backed by real clipboard / spawn logic.
    box.append(item('Copy', { enabled: false }));
    box.append(item('Cut', { enabled: false }));
    box.append(item('Paste', { enabled: false }));
    box.append(sep());
    box.append(item('New Terminal', { enabled: false }));
    box.append(sep());
    box.append(
        item('Edit Wallpaper…', {
            enabled: !!settingsPath,
            onClick: () => {
                try {
                    // setsid → its own group, so it isn't tied to the wallpaper's lifecycle
                    // (the wallpaper respawns on config reload).
                    Gio.Subprocess.new(['setsid', 'gjs', '-m', settingsPath], Gio.SubprocessFlags.NONE);
                } catch (e) {
                    logError(e, 'the-wallpaper: could not launch the settings GUI');
                }
            },
        })
    );

    popover.set_child(box);

    const click = new Gtk.GestureClick({ button: 3 }); // secondary
    click.connect('pressed', (_gesture, _nPress, x, y) => {
        popover.set_pointing_to(new Gdk.Rectangle({ x, y, width: 1, height: 1 }));
        popover.popup();
    });
    widget.add_controller(click);

    return popover;
}
