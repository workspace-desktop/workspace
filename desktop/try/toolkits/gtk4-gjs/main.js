#!/usr/bin/env -S gjs -m
// Throwaway: the test program in GTK4 and GJS, as the shell is written today.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import LayerShell from 'gi://Gtk4LayerShell';

const ICONS = ['org.gnome.Calculator', 'firefox', 'org.gnome.Console', 'org.gnome.DiskUtility',
    'blender', 'kdenlive', 'mpv', 'nemo', 'btop', 'filezilla', 'nvtop', 'elisa'];
const ICON_DIR = '/usr/share/icons/hicolor/scalable/apps';
const BENCH = GLib.getenv('BENCH') ?? '';
const T0 = Number(GLib.getenv('T0') ?? 0);
const now = () => GLib.get_monotonic_time() / 1000;
const log = s => printerr(s);

const CSS = `
window { background: transparent; }
.panel { background: rgba(24,24,28,0.75); color: #eee; border-radius: 12px; }
.clock { background: none; border: none; box-shadow: none; color: #eee; padding: 0 12px; min-height: 0; }
.icon { -gtk-icon-size: 24px; transition: transform 150ms ease-out; }
.icon.big, .cell:hover .icon { transform: scale(1.333); }
popover contents { background: rgba(24,24,28,0.95); color: #eee; border-radius: 12px; }
listview { background: transparent; color: #eee; }
`;

function surface(app, edge, child) {
    const win = new Gtk.Window({application: app});
    LayerShell.init_for_window(win);
    LayerShell.set_layer(win, LayerShell.Layer.TOP);
    for (const e of [edge, LayerShell.Edge.LEFT, LayerShell.Edge.RIGHT])
        LayerShell.set_anchor(win, e, true);
    LayerShell.set_exclusive_zone(win, 40);
    LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.ON_DEMAND);
    win.set_size_request(-1, 40);
    win.set_child(child);
    win.present();
    return win;
}

function icons() {
    const row = new Gtk.Box({spacing: 8, halign: Gtk.Align.CENTER, hexpand: true});
    const images = ICONS.map(name => {
        const image = new Gtk.Image({file: `${ICON_DIR}/${name}.svg`, css_classes: ['icon']});
        const cell = new Gtk.Box({css_classes: ['cell'], width_request: 32});
        image.set_hexpand(true);
        cell.append(image);
        row.append(cell);
        return image;
    });
    return [row, images];
}

function popup(anchor) {
    const pop = new Gtk.Popover({has_arrow: false, autohide: true});
    const box = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 8});
    box.set_size_request(360 - 16, 480 - 16);
    const entry = new Gtk.Entry({placeholder_text: 'Search'});
    const rows = ['مرحبا بالعالم', 'שלום עולם', '日本語のテキスト'];
    for (let i = rows.length; i < 200; i++)
        rows.push(`Row ${i + 1}`);
    const factory = new Gtk.SignalListItemFactory();
    factory.connect('setup', (_f, item) => item.set_child(new Gtk.Label({xalign: 0})));
    factory.connect('bind', (_f, item) => item.get_child().set_label(item.get_item().get_string()));
    const list = new Gtk.ListView({
        model: new Gtk.NoSelection({model: Gtk.StringList.new(rows)}), factory});
    const scroll = new Gtk.ScrolledWindow({child: list, vexpand: true});
    box.append(entry);
    box.append(scroll);
    pop.set_child(box);
    pop.set_parent(anchor);

    let tick = 0;
    pop.connect('map', () => {
        entry.grab_focus();
        if (BENCH !== 'scroll')
            return;
        tick = pop.add_tick_callback(() => {
            const adj = scroll.vadjustment;
            const next = adj.value + 4;
            adj.value = next > adj.upper - adj.page_size ? 0 : next;
            return GLib.SOURCE_CONTINUE;
        });
    });
    pop.connect('unmap', () => tick && pop.remove_tick_callback(tick));
    return pop;
}

const app = new Gtk.Application({application_id: 'dev.try.ToolkitGtk',
    flags: Gio.ApplicationFlags.NON_UNIQUE});
app.connect('activate', () => {
    const css = new Gtk.CssProvider();
    css.load_from_string(CSS);
    Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css,
        Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);

    const bar = new Gtk.Box({css_classes: ['panel']});
    const clock = new Gtk.Button({css_classes: ['clock']});
    const setClock = () => {
        const t = GLib.DateTime.new_now_local();
        clock.label = t.format('%H:%M');
        GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 60 - t.get_second(), () => {
            setClock();
            return GLib.SOURCE_REMOVE;
        });
    };
    setClock();
    const [row, images] = icons();
    bar.append(row);
    bar.append(clock);
    const win = surface(app, LayerShell.Edge.TOP, bar);
    const pop = popup(clock);
    let clicked = 0;
    clock.connect('clicked', () => {
        clicked = now();
        pop.popup();
    });
    // The popup is drawn once the compositor has configured its surface. The surface shares the
    // frame clock of the bar, so the first paint after `map` alone would be too early.
    pop.connect('map', () => {
        const surface = pop.get_surface();
        const laid = surface.connect('layout', () => {
            surface.disconnect(laid);
            const fc = pop.get_frame_clock();
            const id = fc.connect('after-paint', () => {
                fc.disconnect(id);
                log(`popup_ms=${(now() - clicked).toFixed(1)}`);
            });
        });
    });

    if (GLib.getenv('DOCK')) {
        const dock = new Gtk.Box({css_classes: ['panel']});
        dock.append(icons()[0]);
        surface(app, LayerShell.Edge.BOTTOM, dock);
    }

    // The first picture: the first frame that GTK has drawn.
    const fc = win.get_frame_clock();
    const first = fc.connect('after-paint', () => {
        fc.disconnect(first);
        log(`first_frame_ms=${((GLib.get_real_time() / 1e6 - T0) * 1000).toFixed(1)}`);
    });
    // Time per frame: from the start of the frame to the end of painting, on the processor.
    let start = 0;
    fc.connect('before-paint', () => (start = GLib.get_monotonic_time()));
    fc.connect('after-paint', () => BENCH && log(`frame_us=${GLib.get_monotonic_time() - start}`));

    if (BENCH === 'anim') {
        let i = 0;
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => {
            images[i].remove_css_class('big');
            i = (i + 1) % images.length;
            images[i].add_css_class('big');
            return GLib.SOURCE_CONTINUE;
        });
    }
});
log(`pid=${new Gio.Credentials().get_unix_pid()}`);
app.run([]);
