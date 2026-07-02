// Pinned dock — pinned APPS and FILES as square icons, Ubuntu-dock style.
//
//  - an app pin (`{ kind: 'app', app: '<app_id>' }`) launches its .desktop entry
//  - a file pin (`{ kind: 'file', path }`) runs the file if it's executable (AppImages,
//    scripts) and otherwise opens it with the file's associated application
//  - everything launches INSIDE the shell: the bar's WAYLAND_DISPLAY points at the
//    Core's socket and children inherit it
//
// Pins live in `<dataDir>/pins.json` — deliberately this extension's ctx.dataDir, so
// the taskbar's "Pin <app>" (which appends to the same file by uuid) needs no other
// channel; a file monitor makes external writes (taskbar, hand edits) apply live.
// Right-click a pin to unpin it; right-click the dock's padding to pin a new file via
// a file chooser.

export function enable(ctx) {
    const { Gtk, Gdk, Gio, GLib } = ctx;

    // The square-icon metrics are shared dock chrome; whichever dock-family extension
    // enables first installs them (display-guarded — module state resets on reload).
    const display = Gdk.Display.get_default();
    if (display && !display._theshellDockCssInstalled) {
        display._theshellDockCssInstalled = true;
        const css = new Gtk.CssProvider();
        css.load_from_string(
            '.taskbar-item { padding: 2px; min-width: 28px; min-height: 28px; }' +
                '.taskbar-active { border-bottom: 2px solid rgba(80,110,255,0.95); border-radius: 0; }'
        );
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    const box = new Gtk.Box({ spacing: 2 });
    let pins = [];

    const pinsPath = GLib.build_filenamev([ctx.dataDir, 'pins.json']);

    const readPins = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(pinsPath);
            if (!ok) return [];
            const parsed = JSON.parse(new TextDecoder().decode(bytes));
            if (!Array.isArray(parsed)) return [];
            return parsed.filter(
                (p) =>
                    p &&
                    ((p.kind === 'app' && typeof p.app === 'string') ||
                        (p.kind === 'file' && typeof p.path === 'string'))
            );
        } catch (e) {
            return []; // missing/corrupt file → empty dock, never a crash
        }
    };
    const writePins = () => {
        try {
            GLib.file_set_contents(pinsPath, `${JSON.stringify(pins, null, 2)}\n`);
        } catch (e) {
            ctx.logError(e, 'pinned-dock: could not write pins.json');
        }
    };

    const nameOf = (p) => {
        if (p.kind === 'app') {
            const info = Gio.DesktopAppInfo.new(`${p.app}.desktop`);
            return (info && info.get_display_name()) || p.app;
        }
        return GLib.path_get_basename(p.path);
    };

    const iconOf = (p) => {
        if (p.kind === 'app') {
            const info = Gio.DesktopAppInfo.new(`${p.app}.desktop`);
            const icon = info && info.get_icon();
            return icon || Gio.ThemedIcon.new_from_names([p.app, 'application-x-executable']);
        }
        try {
            const f = Gio.File.new_for_path(p.path);
            const info = f.query_info('standard::content-type', Gio.FileQueryInfoFlags.NONE, null);
            const icon = Gio.content_type_get_icon(info.get_content_type() || 'application/octet-stream');
            if (icon) return icon;
        } catch (e) {
            // fall through — a dangling pin still shows a generic icon
        }
        return Gio.ThemedIcon.new_from_names(['text-x-generic']);
    };

    const isExecutable = (path) => {
        try {
            const f = Gio.File.new_for_path(path);
            const info = f.query_info('access::can-execute,standard::content-type', Gio.FileQueryInfoFlags.NONE, null);
            if (info.get_attribute_boolean('access::can-execute')) {
                const ct = info.get_content_type() || '';
                // Directories are "executable" but must open in the file manager.
                return !ct.startsWith('inode/');
            }
        } catch (e) {
            // treat unreadable as non-executable
        }
        return false;
    };

    const launch = (p) => {
        try {
            if (p.kind === 'app') {
                const info = Gio.DesktopAppInfo.new(`${p.app}.desktop`);
                if (info) info.launch([], null);
                else ctx.log(`pinned-dock: no .desktop for '${p.app}'`);
                return;
            }
            if (isExecutable(p.path)) {
                // AppImages, scripts, binaries: run the file itself.
                GLib.spawn_async(null, [p.path], null, GLib.SpawnFlags.DEFAULT, null);
            } else {
                // Any other file: open with its associated application.
                Gio.AppInfo.launch_default_for_uri(Gio.File.new_for_path(p.path).get_uri(), null);
            }
        } catch (e) {
            ctx.logError(e, `pinned-dock: launch failed for ${nameOf(p)}`);
        }
    };

    const render = () => {
        for (let c = box.get_first_child(); c; c = box.get_first_child()) box.remove(c);
        for (const p of pins) {
            const btn = new Gtk.Button();
            btn.add_css_class('flat');
            btn.add_css_class('taskbar-item'); // same square metrics as the taskbar
            const img = Gtk.Image.new_from_gicon(iconOf(p));
            img.set_pixel_size(24);
            btn.set_child(img);
            btn.set_tooltip_text(nameOf(p));
            btn.connect('clicked', () => launch(p));
            box.append(btn);
        }
    };

    const load = () => {
        pins = readPins();
        render();
    };
    load();

    // External writers (the taskbar's "Pin <app>", hand edits) apply live. dataDir is
    // created on first access by ctx, so the monitor always has a directory to watch.
    try {
        const monitor = Gio.File.new_for_path(ctx.dataDir).monitor_directory(
            Gio.FileMonitorFlags.WATCH_MOVES,
            null
        );
        let debounce = 0;
        ctx.connect(monitor, 'changed', (_m, f) => {
            if (!f || f.get_basename() !== 'pins.json') return;
            if (debounce) GLib.source_remove(debounce);
            debounce = ctx.timeoutAdd(150, () => {
                debounce = 0;
                load();
                return GLib.SOURCE_REMOVE;
            });
        });
        ctx.onCleanup(() => monitor.cancel());
    } catch (e) {
        ctx.logError(e, 'pinned-dock: could not watch pins.json (pin adds need a reload)');
    }

    const pinAt = (x) => {
        let i = 0;
        for (let c = box.get_first_child(); c; c = c.get_next_sibling()) {
            const [ok, b] = c.compute_bounds(box);
            if (ok && x >= b.get_x() && x <= b.get_x() + b.get_width()) return pins[i];
            i += 1;
        }
        return null;
    };

    const pickFile = () => {
        try {
            const dialog = new Gtk.FileDialog({ title: 'Pin a file to the dock' });
            dialog.open(null, null, (d, res) => {
                try {
                    const file = d.open_finish(res);
                    const path = file && file.get_path();
                    if (path && !pins.some((q) => q.kind === 'file' && q.path === path)) {
                        pins.push({ kind: 'file', path });
                        writePins();
                        render();
                    }
                } catch (e) {
                    // dismissed — not an error
                }
            });
        } catch (e) {
            ctx.logError(e, 'pinned-dock: file dialog failed');
        }
    };

    return {
        widget: box,
        contextMenu: (x) => {
            const p = pinAt(typeof x === 'number' ? x : -1);
            if (p) {
                return [
                    { label: `Open ${nameOf(p)}`, activate: () => launch(p) },
                    {
                        label: `Unpin ${nameOf(p)}`,
                        activate: () => {
                            pins = pins.filter((q) => q !== p);
                            writePins();
                            render();
                        },
                    },
                ];
            }
            return [{ label: 'Pin a file…', activate: () => pickFile() }];
        },
    };
}

export function disable() {
    // Monitors/timers were ctx-tracked; nothing else to free.
}
