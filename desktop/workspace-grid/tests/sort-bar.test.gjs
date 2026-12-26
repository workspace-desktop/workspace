// The app grid's sort bar in every bundled theme, light and dark: each button
// is a pill in every state, the chosen one included, and the bar keeps clear of
// the top edge of the sheet.
//
//   python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-grid/tests/sort-bar.test.gjs
//
// Set WORKSPACE_SHEETS to a folder to keep the pictures.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk';
import { privateBuses } from '../../workspace-settings/tests/private-buses.js';
import { installUserTheme } from '../../workspace-theme/theme.js';
import { GRID_CSS, SORT_BAR_TOP } from '../style.js';

privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
if (GLib.get_user_data_dir() !== `${root}/xdg_data_home`) throw new Error('Expected the private test fixture');
const here = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const themes = `${here}/../../config/themes`;
const read = (path) => new TextDecoder().decode(GLib.file_get_contents(path)[1]);
const write = (path, text) => {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
    GLib.file_set_contents(path, text);
};
write(`${root}/xdg_config_home/workspace/config.json`, '{"shell":{"accent":"#ed5b00","transparency":0.5}}');
Gtk.init();
const gtk = Gtk.Settings.get_default();
gtk.gtk_enable_animations = false;

const failures = [];
const expect = (ok, message) => { if (!ok) failures.push(message); };
const { PRELIGHT, ACTIVE } = Gtk.StateFlags;
const STATES = [['normal', 0], ['hover', PRELIGHT], ['pressed', ACTIVE], ['pressed and hover', ACTIVE | PRELIGHT]];

let buttons = [];
let sheetBox = null;
let bar = null;
function sheet() {
    buttons = [];
    const win = new Gtk.Window({ default_width: 900, default_height: 260, title: 'Sort bar' });
    win.add_css_class('workspace-grid-window');
    const body = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, vexpand: true, css_classes: ['workspace-grid'], margin_top: 20 });
    sheetBox = body;
    // The same bar as grid.js builds: one chosen sort, the others plain.
    bar = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER, css_classes: ['sort-bar'], margin_top: SORT_BAR_TOP });
    for (const [label, chosen] of [['Custom', true], ['A to Z', false], ['Newest', false], ['Oldest', false]]) {
        const b = new Gtk.Button({ label, css_classes: chosen ? ['suggested-action'] : [] });
        buttons.push([`${label}${chosen ? ' (chosen)' : ''}, normal`, b]);
        bar.append(b);
    }
    body.append(bar);
    // Every state, on a chosen and on a plain button.
    for (const chosen of [true, false]) {
        const row = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER, css_classes: ['sort-bar'], margin_top: 12 });
        for (const [state, flags] of STATES) {
            const b = new Gtk.Button({ label: 'A to Z', css_classes: chosen ? ['suggested-action'] : [] });
            if (flags) b.set_state_flags(flags, false);
            buttons.push([`${chosen ? 'chosen' : 'plain'}, ${state}`, b]);
            row.append(b);
        }
        body.append(row);
    }
    win.set_child(body);
    win.present();
    return win;
}

const settle = (ms = 120) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    done();
    return GLib.SOURCE_REMOVE;
}));

function picture(widget) {
    const [w, h] = [widget.get_width(), widget.get_height()];
    const snapshot = new Gtk.Snapshot();
    new Gtk.WidgetPaintable({ widget }).snapshot(snapshot, w, h);
    const renderer = new Gsk.CairoRenderer();
    renderer.realize(null);
    const texture = renderer.render_texture(snapshot.to_node(), new Graphene.Rect({ size: new Graphene.Size({ width: w, height: h }) }));
    renderer.unrealize();
    return texture;
}

// A pill's corner shows the sheet behind it: the pixel three in from the corner
// of the button's box lies outside any radius of half the height, and inside
// the 8 px radius that turned the chosen button into a rounded square.
function check(texture, win, label) {
    const pixbuf = GdkPixbuf.Pixbuf.new_from_stream(Gio.MemoryInputStream.new_from_bytes(texture.save_to_png_bytes()), null);
    const data = pixbuf.get_pixels();
    const [n, stride] = [pixbuf.get_n_channels(), pixbuf.get_rowstride()];
    const at = (x, y) => {
        const o = Math.round(y) * stride + Math.round(x) * n;
        return [data[o], data[o + 1], data[o + 2]];
    };
    const rect = (w) => {
        const [, r] = w.compute_bounds(win);
        return { x: r.get_x(), y: r.get_y(), w: r.get_width(), h: r.get_height() };
    };
    const near = (a, b) => a.every((v, i) => Math.abs(v - b[i]) < 16);
    for (const [name, b] of buttons) {
        const r = rect(b);
        const sheetColour = at(r.x - 3, r.y + r.h / 2);
        const fill = at(r.x + r.w / 2, r.y + r.h - 4);
        const corners = [[r.x + 3, r.y + 3], [r.x + r.w - 4, r.y + 3], [r.x + 3, r.y + r.h - 4], [r.x + r.w - 4, r.y + r.h - 4]];
        for (const [x, y] of corners) {
            expect(near(at(x, y), sheetColour), `${label}: ${name} is not a pill (corner ${at(x, y)}, sheet ${sheetColour}, fill ${fill})`);
        }
    }
    const gap = rect(bar).y - rect(sheetBox).y;
    expect(gap >= 12, `${label}: the sort bar sits ${gap} px under the sheet's top edge`);
}

const css = new Gtk.CssProvider();
css.load_from_string(GRID_CSS);
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
const theme = `${root}/xdg_config_home/workspace/theme.css`;
const iface = Gio.Settings.new('org.gnome.desktop.interface');
const out = GLib.getenv('WORKSPACE_SHEETS');
if (out) GLib.mkdir_with_parents(out, 0o755);

async function run() {
    write(theme, '');
    const watches = installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent: true });
    const names = ['stock', 'workspace', 'garden', 'mono', 'nord', 'river', 'sunset', 'meadow', 'olive', 'silver'];
    for (const name of names) {
        write(theme, name === 'stock' ? '' : read(`${themes}/${name}.css`));
        await settle(400); // the theme watch waits 150 ms
        for (const dark of [false, true]) {
            iface.set_string('color-scheme', dark ? 'prefer-dark' : 'default');
            if ('gtk_interface_color_scheme' in gtk) gtk.gtk_interface_color_scheme = dark ? 2 : 3;
            await settle();
            const win = sheet();
            await settle(300);
            const label = `${name} ${dark ? 'dark' : 'light'}`;
            const texture = picture(win);
            if (out) texture.save_to_png(`${out}/sort-bar-${name}-${dark ? 'dark' : 'light'}.png`);
            check(texture, win, label);
            win.destroy();
        }
    }
    for (const w of watches) w.cancel();
}

const loop = new GLib.MainLoop(null, false);
run().catch((e) => failures.push(`${e}\n${e.stack}`)).finally(() => loop.quit());
loop.run();
if (failures.length) {
    for (const f of failures) printerr(`FAIL ${f}`);
    throw new Error(`${failures.length} sort bar checks failed`);
}
print('The sort bar is a row of pills in every theme and state, clear of the sheet edge.');
