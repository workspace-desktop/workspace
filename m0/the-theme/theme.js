// User theming — one plain CSS file, every shell surface, hot reload.
//
// Each GTK component calls installUserTheme() once after Gtk.init. It loads
//   $THESHELL_THEME  ||  ~/.config/theshell/theme.css
// at USER priority — above the components' built-in APPLICATION-priority styles,
// below nothing — so a theme can restyle any documented class (see THEMING.md)
// with everything GTK CSS offers, gradients included. A FileMonitor applies edits
// live (150ms debounce); a missing file simply means "no theme". Parse errors are
// logged and never break the component (GTK keeps whatever parsed).
//
// This file is shared source (imported cross-component like the-launcher's
// apps.js), NOT a separate process.

export function installUserTheme({ Gtk, Gdk, Gio, GLib }) {
    const display = Gdk.Display.get_default();
    if (!display) return null;

    const path =
        GLib.getenv('THESHELL_THEME') ||
        GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'theme.css']);

    const provider = new Gtk.CssProvider();
    provider.connect('parsing-error', (_p, section, error) => {
        log(`[theme] CSS parse error at ${section.to_string()}: ${error.message}`);
    });
    Gtk.StyleContext.add_provider_for_display(display, provider, Gtk.STYLE_PROVIDER_PRIORITY_USER);

    const load = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(path);
            provider.load_from_string(ok ? new TextDecoder().decode(bytes) : '');
        } catch (e) {
            provider.load_from_string(''); // missing/unreadable -> no theme, never a crash
        }
    };
    load();

    // Watch the FILE's directory (the file may not exist yet; editors replace via
    // rename). One debounced reload per edit burst.
    try {
        // First run: ~/.config/theshell may not exist yet — monitoring a missing
        // directory fails silently and hot-reload would never arm.
        GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
        const dir = Gio.File.new_for_path(GLib.path_get_dirname(path));
        const monitor = dir.monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
        let debounce = 0;
        monitor.connect('changed', (_m, f, otherFile) => {
            // Atomic-save editors write a temp file and RENAME it over the target: the
            // destination arrives as `otherFile`, so match either side.
            const base = GLib.path_get_basename(path);
            const hit = (g) => g && g.get_basename() === base;
            if (!hit(f) && !hit(otherFile)) return;
            if (debounce) GLib.source_remove(debounce);
            debounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => {
                debounce = 0;
                load();
                return GLib.SOURCE_REMOVE;
            });
        });
        return monitor; // caller keeps it alive (GC would silently stop the reloads)
    } catch (e) {
        return null; // watch failed: the theme still applied once
    }
}
