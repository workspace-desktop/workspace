// Every control in every bundled theme, light and dark, drawn on one sheet.
// The app theme on disk is empty, as a third-party GTK theme is once GTK has
// failed to load it again, so a control that counts on it shows up here.
//
//   python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-settings/tests/controls.test.gjs
//
// Set WORKSPACE_SHEETS to a folder to keep the pictures.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk';
import { privateBuses } from './private-buses.js';
import { installUserTheme } from '../../workspace-theme/theme.js';
import { wrapTip } from '../../workspace-theme/tooltip.js';

privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
if (GLib.get_user_data_dir() !== `${root}/xdg_data_home`) throw new Error('Expected the private Settings fixture');
const here = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const themes = `${here}/../../config/themes`;
const read = (path) => new TextDecoder().decode(GLib.file_get_contents(path)[1]);
const write = (path, text) => {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
    GLib.file_set_contents(path, text);
};
write(`${root}/xdg_data_home/themes/Empty/gtk-4.0/gtk.css`, '');
write(`${root}/xdg_config_home/gtk-4.0/settings.ini`, '[Settings]\ngtk-theme-name=Empty\n');
write(`${root}/xdg_config_home/workspace/config.json`, '{"shell":{"accent":"#ed5b00"}}');
Gtk.init();
const gtk = Gtk.Settings.get_default();
gtk.gtk_enable_animations = false;

const failures = [];
const expect = (ok, message) => { if (!ok) failures.push(message); };

const { PRELIGHT, FOCUSED, FOCUS_VISIBLE, CHECKED, INSENSITIVE, ACTIVE } = Gtk.StateFlags;
const STATES = [['Normal', 0], ['Hover', PRELIGHT], ['Focus', FOCUSED | FOCUS_VISIBLE], ['Pressed', ACTIVE], ['Disabled', INSENSITIVE]];
const force = (w, flags) => {
    if (flags === INSENSITIVE) w.set_sensitive(false);
    else if (flags) w.set_state_flags(flags, false);
    return w;
};
const scale = () => {
    const s = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, 100, 1);
    s.set_value(40);
    s.set_size_request(120, -1);
    return s;
};
const tip = (text) => {
    // The same nodes GTK's tooltip window has.
    const box = new Gtk.Box({ css_name: 'tooltip', css_classes: ['background'], halign: Gtk.Align.START });
    const inner = new Gtk.Box();
    inner.append(new Gtk.Label({ label: wrapTip(text), wrap: true, max_width_chars: 70, xalign: 0 }));
    box.append(inner);
    return box;
};
const LONG = '/home/someone/Pictures/Wallpaper/a-very-long-folder-name-without-any-space/2026-12-17/holiday_at_the_lake_panorama_stitched_final_version_2.webp';
const ROWS = [
    ['Button', () => new Gtk.Button({ label: 'Choose image…' })],
    ['Suggested', () => new Gtk.Button({ label: 'Apply', css_classes: ['suggested-action'] })],
    ['Destructive', () => new Gtk.Button({ label: 'Remove', css_classes: ['destructive-action'] })],
    ['Flat', () => new Gtk.Button({ label: 'Details', css_classes: ['flat'] })],
    ['Toggle on', () => new Gtk.ToggleButton({ label: 'Bold', active: true })],
    ['Drop-down', () => Gtk.DropDown.new_from_strings(['All workspaces', 'Workspace 1'])],
    ['Entry', () => new Gtk.Entry({ placeholder_text: 'Name', width_chars: 11, max_width_chars: 11 })],
    ['Search', () => new Gtk.SearchEntry({ placeholder_text: 'Search' })],
    ['Spin button', () => new Gtk.SpinButton({ adjustment: new Gtk.Adjustment({ lower: 0, upper: 99, step_increment: 1, value: 12 }) })],
    ['Font', () => new Gtk.FontDialogButton({ dialog: new Gtk.FontDialog() })],
    ['Switch off', () => new Gtk.Switch()],
    ['Switch on', () => new Gtk.Switch({ active: true })],
    ['Slider', scale],
    ['Slider, mark', () => {
        const s = scale();
        s.add_mark(50, Gtk.PositionType.BOTTOM, null);
        return s;
    }],
    ['Check off', () => new Gtk.CheckButton({ label: 'Check' })],
    ['Check on', () => new Gtk.CheckButton({ label: 'Check', active: true })],
    ['Radio off', () => new Gtk.CheckButton({ label: 'Radio', group: new Gtk.CheckButton() })],
    ['Radio on', () => new Gtk.CheckButton({ label: 'Radio', group: new Gtk.CheckButton(), active: true })],
];

let parts = {};
function sheet(windowClass) {
    parts = {};
    const win = new Gtk.Window({ default_width: 1100, default_height: 1000, title: 'Controls' });
    win.add_css_class(windowClass);
    const page = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 16, margin_top: 20, margin_bottom: 20, margin_start: 20, margin_end: 20 });
    const card = new Gtk.Box({ css_classes: ['settings-card'] });
    const grid = new Gtk.Grid({ column_spacing: 22, row_spacing: 10, margin_top: 14, margin_bottom: 14, margin_start: 16, margin_end: 16, hexpand: true });
    STATES.forEach(([name], i) => grid.attach(new Gtk.Label({ label: name, xalign: 0, css_classes: ['dim-label'] }), i + 1, 0, 1, 1));
    ROWS.forEach(([name, make], r) => {
        grid.attach(new Gtk.Label({ label: name, xalign: 0 }), 0, r + 1, 1, 1);
        STATES.forEach(([state, flags], i) => {
            const w = make();
            w.halign = Gtk.Align.START;
            w.valign = Gtk.Align.CENTER;
            let target = w;
            // The state goes on the node that draws it.
            if (w instanceof Gtk.DropDown) target = w.get_first_child();
            if (w instanceof Gtk.CheckButton) {
                const mark = w.get_first_child();
                parts[`${name} ${state}`] = mark;
                if (flags !== INSENSITIVE) force(mark, flags);
            }
            if (w instanceof Gtk.FontDialogButton) target = w.get_first_child();
            // GTK marks the entry itself as focused, next to its text.
            if (flags === INSENSITIVE) target = w;
            force(target, flags);
            if (state === 'Focus' && (w instanceof Gtk.Editable)) w.set_state_flags(Gtk.StateFlags.FOCUS_WITHIN, false);
            parts[`${name} ${state} whole`] = w;
            grid.attach(w, i + 1, r + 1, 1, 1);
        });
    });
    card.append(grid);
    page.append(card);

    const foot = new Gtk.Box({ spacing: 20 });
    const list = new Gtk.ListBox({ css_classes: ['boxed-list'], valign: Gtk.Align.START, width_request: 190 });
    for (const t of ['First row', 'Chosen row', 'Third row']) {
        list.append(new Gtk.ListBoxRow({ child: new Gtk.Label({ label: t, xalign: 0, margin_top: 8, margin_bottom: 8, margin_start: 10, margin_end: 10 }) }));
    }
    list.select_row(list.get_row_at_index(1));
    foot.append(list);
    // A popover's own nodes, drawn in the page.
    const pop = new Gtk.Box({ css_name: 'popover', css_classes: ['background', 'menu'], valign: Gtk.Align.START });
    const contents = new Gtk.Box({ css_name: 'contents', orientation: Gtk.Orientation.VERTICAL, width_request: 150 });
    for (const t of ['Open', 'Rename…', 'Remove']) contents.append(new Gtk.Button({ label: t, css_classes: ['flat'] }));
    pop.append(contents);
    foot.append(pop);
    const dialog = new Gtk.Box({ css_classes: ['settings-dialog'], orientation: Gtk.Orientation.VERTICAL, spacing: 10, valign: Gtk.Align.START });
    const inner = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10, margin_top: 14, margin_bottom: 14, margin_start: 14, margin_end: 14 });
    inner.append(new Gtk.Label({ label: 'Remove this profile?', xalign: 0 }));
    const buttons = new Gtk.Box({ spacing: 8 });
    buttons.append(new Gtk.Button({ label: 'Cancel' }));
    buttons.append(new Gtk.Button({ label: 'Keep', css_classes: ['suggested-action'] }));
    inner.append(buttons);
    dialog.append(inner);
    foot.append(dialog);
    const tips = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    parts.tip = tip('Settings');
    parts.longTip = tip(LONG);
    tips.append(parts.tip);
    tips.append(parts.longTip);
    foot.append(tips);
    page.append(foot);
    win.set_child(page);
    win.present();
    return { win, page };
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

const lum = ([r, g, b]) => [r, g, b].map((v) => {
    const c = v / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
}).reduce((sum, v, i) => sum + v * [0.2126, 0.7152, 0.0722][i], 0);
const contrast = (a, b) => {
    const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x);
    return (hi + 0.05) / (lo + 0.05);
};

// The strongest contrast with the card along a line from outside the mark to its middle.
function check(texture, win, label) {
    const pixbuf = GdkPixbuf.Pixbuf.new_from_bytes
        ? new Gio.MemoryInputStream() && GdkPixbuf.Pixbuf.new_from_stream(Gio.MemoryInputStream.new_from_bytes(texture.save_to_png_bytes()), null)
        : null;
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
    for (const [kind, round] of [['Check', false], ['Radio', true]]) {
        for (const state of ['Normal', 'Hover', 'Focus']) {
            const off = rect(parts[`${kind} off ${state}`]);
            const cy = off.y + off.h / 2;
            const card = at(off.x - 5, cy);
            let best = 1;
            for (let dx = 0; dx < 4; dx++) best = Math.max(best, contrast(at(off.x + dx, cy), card));
            expect(best >= 3, `${label}: the ${kind} box that is off has only ${best.toFixed(1)}:1 (${state})`);
            const on = rect(parts[`${kind} on ${state}`]);
            let mark = 1;
            const fill = at(on.x + 3, on.y + on.h / 2);
            for (let y = on.y + 4; y < on.y + on.h - 4; y++) {
                for (let x = on.x + 4; x < on.x + on.w - 4; x++) mark = Math.max(mark, contrast(at(x, y), fill));
            }
            expect(mark >= 3, `${label}: the mark of a ${kind} that is on has only ${mark.toFixed(1)}:1 (${state})`);
            const corner = contrast(at(on.x + 1, on.y + 1), at(on.x + on.w / 2, on.y + 2));
            if (round) expect(corner > 1.5, `${label}: the radio button is square (${state})`);
        }
    }
    const tipBox = rect(parts.tip);
    expect(tipBox.h >= 26, `${label}: the tooltip has no padding`);
    // Its edge or its fill stands out from the page.
    const beside = at(tipBox.x - 6, tipBox.y + tipBox.h / 2);
    const edge = Math.max(...[0, 1, 4].map((dx) => contrast(at(tipBox.x + dx, tipBox.y + tipBox.h / 2), beside)));
    expect(edge >= 1.3, `${label}: the tooltip does not stand out from the page (${edge.toFixed(2)}:1)`);
    expect(rect(parts.longTip).w <= 560, `${label}: a long path makes the tooltip ${rect(parts.longTip).w} px wide`);
    for (const [name, pad] of [['Button', 16], ['Drop-down', 16], ['Font', 12]]) {
        const w = parts[`${name} Normal whole`];
        const child = (w instanceof Gtk.Button ? w : w.get_first_child()).get_first_child();
        const free = rect(w).w - rect(child).w;
        expect(free >= pad, `${label}: ${name} has only ${free} px of padding`);
    }
    expect(parts['Drop-down Normal whole'].get_height() >= 28, `${label}: the drop-down is too low`);
    for (const name of ['Slider', 'Slider, mark']) {
        for (const state of ['Normal', 'Hover', 'Disabled']) {
            let thumb = parts[`${name} ${state} whole`].get_first_child();
            while (thumb && thumb.css_name !== 'trough') thumb = thumb.get_next_sibling();
            thumb = thumb.get_first_child();
            while (thumb && thumb.css_name !== 'slider') thumb = thumb.get_next_sibling();
            const r = rect(thumb);
            expect(r.w === r.h && r.w <= 20, `${label}: the handle of a ${name} is ${r.w} by ${r.h} (${state})`);
            // In the corner of a round handle lies the card, not the handle.
            const [corner, beside] = [at(r.x + 1, r.y + 1), at(r.x - 3, r.y - 3)];
            expect(corner.every((v, i) => Math.abs(v - beside[i]) < 14), `${label}: the handle of a ${name} is square (${state})`);
        }
    }
    const entry = parts['Search Normal whole'];
    const icon = rect(entry.get_first_child());
    expect(icon.x - rect(entry).x >= 4, `${label}: the search icon touches the border`);
}

const css = new Gtk.CssProvider();
css.load_from_path(`${here}/../style.css`);
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
const theme = `${root}/xdg_config_home/workspace/theme.css`;
const iface = Gio.Settings.new('org.gnome.desktop.interface');
const out = GLib.getenv('WORKSPACE_SHEETS');
if (out) GLib.mkdir_with_parents(out, 0o755);
const only = GLib.getenv('WORKSPACE_SHEET_THEME');

async function run() {
    write(theme, '');
    const watches = installUserTheme({ Gtk, Gdk, Gio, GLib });
    expect(gtk.gtk_theme_name === 'Default', `The shell draws its controls on the app theme ${gtk.gtk_theme_name}`);
    const names = ['stock', 'garden', 'workspace', 'nord', 'sunset', 'mono', 'river', 'meadow', 'olive', 'silver'].filter((n) => !only || n === only);
    for (const name of names) {
        write(theme, name === 'stock' ? '' : read(`${themes}/${name}.css`));
        await settle(400); // the theme watch waits 150 ms
        for (const dark of [false, true]) {
            iface.set_string('color-scheme', dark ? 'prefer-dark' : 'default');
            if ('gtk_interface_color_scheme' in gtk) gtk.gtk_interface_color_scheme = dark ? 2 : 3;
            await settle();
            const { win } = sheet('workspace-settings');
            await settle(300);
            const label = `${name} ${dark ? 'dark' : 'light'}`;
            const texture = picture(win);
            if (out) texture.save_to_png(`${out}/${name}-${dark ? 'dark' : 'light'}.png`);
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
    throw new Error(`${failures.length} control checks failed`);
}
print('Every control reads in every theme, light and dark.');
