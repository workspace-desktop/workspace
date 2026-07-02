// App grid button — the 9-dot dock button that opens the-grid (the paginated app
// grid). the-grid is a UNIQUE GApplication: the first spawn shows it, every later
// spawn lands as an `activate` on the resident instance, which toggles visibility —
// so this button is stateless and hot-reload-safe (no pid to lose).

export function enable(ctx) {
    const { Gtk, Gio, GLib } = ctx;

    // the-grid lives next to the bar in the shell tree; THESHELL_ROOT (exported by
    // the supervisor) wins so a packaged layout can relocate it.
    const root = GLib.getenv('THESHELL_ROOT');
    const selfDir = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
    const script = root
        ? GLib.build_filenamev([root, 'the-grid', 'run-grid.sh'])
        : GLib.build_filenamev([selfDir, '..', '..', '..', 'the-grid', 'run-grid.sh']);

    const toggleGrid = () => {
        try {
            // CORE_WAYLAND_DISPLAY: the bar already lives on the Core's socket.
            const env = GLib.get_environ().filter((e) => !e.startsWith('CORE_WAYLAND_DISPLAY='));
            env.push(`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`);
            const launcher = Gio.SubprocessLauncher.new(Gio.SubprocessFlags.NONE);
            launcher.set_environ(env);
            launcher.spawnv(['setsid', script]);
        } catch (e) {
            ctx.logError(e, 'app-grid: could not spawn the-grid');
        }
    };

    // CENTER on both axes: the slot box would otherwise stretch the button across
    // the bar's thickness (a wide row on a thick dock instead of a square).
    const btn = new Gtk.Button({
        icon_name: 'view-app-grid-symbolic',
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.CENTER,
    });
    btn.add_css_class('flat');
    btn.add_css_class('taskbar-item'); // dock-square metrics when the dock CSS is present
    btn.set_tooltip_text('Applications');
    btn.connect('clicked', toggleGrid);

    return {
        widget: btn,
        contextMenu: () => [{ label: 'Open app grid', activate: toggleGrid }],
    };
}

export function disable() {}
