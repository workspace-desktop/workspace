// Settings gear — proves bus WRITE (SetLayout) and richer widgets (MenuButton +
// Popover). Clicking a mode sets it for the current workspace; the popover dismisses on
// click-outside / Escape via the compositor's popup grab.

const MODES = [
    ['Tiling — BSP', 'tiled'],
    ['Tiling — Rows', 'rows'],
    ['Mixed — BSP', 'mixed'],
    ['Mixed — Rows', 'mixed-rows'],
    ['Floating', 'floating'],
];

export function enable(ctx) {
    const { Gtk } = ctx;
    // tooltip + accessible LABEL so the icon-only button has a name for screen readers.
    const btn = new Gtk.MenuButton({
        icon_name: 'preferences-system-symbolic',
        tooltip_text: 'Windowing mode',
    });
    btn.update_property([Gtk.AccessibleProperty.LABEL], ['Windowing mode']);
    const pop = new Gtk.Popover();
    pop.add_css_class('theshell-menu');
    pop.add_css_class('tiling-menu');
    // Open the menu AWAY from the bar's edge so it isn't pushed off-screen (a bottom bar's
    // menu opens upward, a left bar's to the right, etc.). Re-read on each open so it tracks
    // a live edge flip (the bar editor reconciles the edge without restarting).
    const EDGE_POSITION = {
        top: Gtk.PositionType.BOTTOM,
        bottom: Gtk.PositionType.TOP,
        left: Gtk.PositionType.RIGHT,
        right: Gtk.PositionType.LEFT,
    };
    const placeMenu = () => pop.set_position(EDGE_POSITION[ctx.barEdge] ?? Gtk.PositionType.BOTTOM);
    placeMenu();
    ctx.connect(btn, 'notify::active', () => {
        if (btn.get_active()) placeMenu();
    });
    const menu = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 2,
        margin_top: 6,
        margin_bottom: 6,
        margin_start: 6,
        margin_end: 6,
    });

    const heading = new Gtk.Label({ label: 'Windowing mode', xalign: 0 });
    heading.add_css_class('dim-label');
    menu.append(heading);

    for (const [text, mode] of MODES) {
        const item = new Gtk.Button({ label: text, has_frame: false });
        item.get_child().set_halign(Gtk.Align.START);
        ctx.connect(item, 'clicked', () => {
            ctx.setLayout(mode);
            pop.popdown();
        });
        menu.append(item);
    }

    // Wallpaper… — opens the standalone settings dialog (a separate process), only when the
    // shell root is known and the dialog is present, so this degrades cleanly elsewhere.
    const root = ctx.GLib.getenv('THESHELL_ROOT');
    const wpSettings = root
        ? ctx.GLib.build_filenamev([root, 'the-wallpaper', 'settings.js'])
        : null;
    if (wpSettings && ctx.GLib.file_test(wpSettings, ctx.GLib.FileTest.EXISTS)) {
        menu.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL }));
        const wpBtn = new Gtk.Button({ label: 'Wallpaper…', has_frame: false });
        wpBtn.get_child().set_halign(Gtk.Align.START);
        ctx.connect(wpBtn, 'clicked', () => {
            pop.popdown();
            try {
                // setsid → its own session/group, so the dialog isn't tied to the bar's
                // process group (the bar respawns on every config edit; an in-group dialog
                // would be orphaned from teardown). It self-closes when the Core exits.
                ctx.Gio.Subprocess.new(
                    ['setsid', 'gjs', '-m', wpSettings],
                    ctx.Gio.SubprocessFlags.NONE
                );
            } catch (e) {
                logError(e, '[settings-gear] could not launch wallpaper settings');
            }
        });
        menu.append(wpBtn);
    }

    pop.set_child(menu);
    btn.set_popover(pop);
    return btn;
}

export function disable() {
    // The Popover is owned by the MenuButton; removing the button disposes both.
}
