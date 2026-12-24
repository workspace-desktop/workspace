// App grid button: the 9-dot dock button that opens workspace-grid (the paginated app
// grid). workspace-grid is a UNIQUE GApplication (org.workspacedesktop.Grid). While one runs, a
// click calls its `toggle` action over D-Bus; with none running, the click starts
// one, which shows itself. The pointer coming onto the button starts the grid
// hidden (`--prewarm`, or the `prewarm` action of a running one), so the click
// that likely follows finds it ready. An instance exits after 5 minutes closed
// (a minute when it was never shown, or in low memory mode). The button is
// stateless and hot-reload-safe (no pid to lose).

import { sizeDockButton } from '../../indicators.js';

export function enable(ctx) {
    const { Gtk, Gio, GLib } = ctx;

    // workspace-grid lives next to the bar in the shell tree; WORKSPACE_ROOT (exported by
    // the supervisor) wins so a packaged layout can relocate it.
    const root = GLib.getenv('WORKSPACE_ROOT');
    const selfDir = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
    const script = root
        ? GLib.build_filenamev([root, 'workspace-grid', 'run-grid.sh'])
        : GLib.build_filenamev([selfDir, '..', '..', '..', 'workspace-grid', 'run-grid.sh']);

    const spawnGrid = (args) => {
        try {
            // CORE_WAYLAND_DISPLAY: the bar already lives on the Core's socket.
            // spawnDetached starts the grid outside the bar's cgroup, so a bar
            // restart leaves it running; run-grid.sh adds its own layer-shell preload.
            ctx.spawnDetached([script, ...args], 'app-grid',
                [`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`]);
        } catch (e) {
            ctx.logError(e, 'app-grid: could not spawn workspace-grid');
        }
    };
    // Activate `name` on the running grid; `otherwise` runs when none does it
    // (none runs, it is just exiting, or it is older and lacks the action). A busy
    // grid that answers late still does it, and a second toggle would undo that.
    // NO_AUTO_START: nothing on the bus may start a grid for us.
    const gridAction = (name, otherwise) => {
        Gio.DBus.session.call(
            'org.workspacedesktop.Grid', '/org/workspacedesktop/Grid', 'org.gtk.Actions', 'Activate',
            new GLib.Variant('(sava{sv})', [name, [], {}]), null,
            Gio.DBusCallFlags.NO_AUTO_START, 1000, null,
            (conn, res) => {
                try {
                    conn.call_finish(res);
                } catch (e) {
                    if (!e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.TIMED_OUT)) otherwise();
                }
            });
    };
    const toggleGrid = () => gridAction('toggle', () => spawnGrid([]));
    // At most one pre-warm per half minute: hovering back and forth over the
    // dock must not start a process each time.
    const PREWARM_EVERY_US = 30 * 1e6;
    let prewarmedAt = -PREWARM_EVERY_US;
    const prewarmGrid = () => {
        const now = GLib.get_monotonic_time();
        if (now - prewarmedAt < PREWARM_EVERY_US) return;
        prewarmedAt = now;
        gridAction('prewarm', () => spawnGrid(['--prewarm']));
    };

    // Scales with the bar, like the icons of a dock.
    const btn = new Gtk.Button();
    const img = Gtk.Image.new_from_icon_name('view-app-grid-symbolic');
    btn.set_child(img);
    const size = () => {
        const side = sizeDockButton({ Gtk }, btn, ctx);
        // Floor 16: GNOME icon themes aren't designed below it (thin bars). Symbolic
        // glyphs keep a little more air than app icons, or the grid reads as a blob.
        img.set_pixel_size(Math.max(16, side - 12));
    };
    size();
    ctx.onBarChanged(() => size());
    btn.add_css_class('flat');
    btn.add_css_class('taskbar-item'); // dock-square metrics when the dock CSS is present
    btn.set_tooltip_text('Applications');
    btn.connect('clicked', toggleGrid);
    const hover = new Gtk.EventControllerMotion();
    hover.connect('enter', prewarmGrid);
    btn.add_controller(hover);

    return {
        widget: btn,
        contextMenu: () => [{ label: 'Open app grid', activate: toggleGrid }],
    };
}

export function disable() {}
