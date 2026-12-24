// Draws pictures of one widget, away from the desktop. cli.js starts it on a
// display of its own. stdin is one JSON text:
//   { id, dir, live, settings, scheme, font, theme, textSize, jobs: [{ tree, size, out, error }] }
// stdout is one JSON text per job: { overflow: { x, y }, notes, width, height }.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk?version=4.0';
import Pango from 'gi://Pango';
import { installUserTheme } from '../workspace-theme/theme.js';
import { READING_MIN_ALPHA } from '../workspace-theme/translucency.js';
import { Card } from './lib/card.js';
import { runMain, stdin } from './lib/stdio.js';
import { readAll } from './lib/lines.js';
import { widgetAt } from './lib/store.js';

const SCALE = 2;
const MARGIN = 28;

const frames = (widget, n) => new Promise((resolve) => {
    widget.add_tick_callback(() => {
        if (--n > 0) return GLib.SOURCE_CONTINUE;
        resolve();
        return GLib.SOURCE_REMOVE;
    });
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => { resolve(); return GLib.SOURCE_REMOVE; });
});

const color = (text) => { const c = new Gdk.RGBA(); c.parse(text); return c; };
const rect = (w, h) => new Graphene.Rect().init(0, 0, w, h);

// A soft evening sky, so that a see-through pane shows what it does.
function background(snapshot, w, h, dark) {
    const stops = (dark ? ['#16233b', '#3b3557', '#7a4a4f'] : ['#8fb4d8', '#c9bfd8', '#f0c9a8'])
        .map((c, i) => new Gsk.ColorStop({ offset: i / 2, color: color(c) }));
    snapshot.append_linear_gradient(rect(w, h), new Graphene.Point({ x: 0, y: 0 }), new Graphene.Point({ x: w * 0.4, y: h }), stops);
}

async function picture(window, spec, widget, { tree, size, out, error }) {
    const notes = [];
    const card = new Card(widget, { note: (t) => notes.push(t), pictureScale: SCALE, test: !spec.live });
    card.settings = spec.settings;
    card.setSize(size, spec.textSize);
    if (tree) card.show(tree);
    else card.message('This widget has a problem', error ?? '');
    const frame = new Gtk.Box({ halign: Gtk.Align.START, valign: Gtk.Align.START });
    frame.append(card.root);
    window.child = frame;
    window.set_default_size(card.width, card.height);
    await frames(window, 4);
    await card.settled();
    await frames(window, 4);
    const [w, h] = [card.width + 2 * MARGIN, card.height + 2 * MARGIN];
    if (out) {
        const snapshot = new Gtk.Snapshot();
        snapshot.scale(SCALE, SCALE);
        background(snapshot, w, h, spec.scheme === 'dark');
        snapshot.translate(new Graphene.Point({ x: MARGIN, y: MARGIN }));
        new Gtk.WidgetPaintable({ widget: card.root }).snapshot(snapshot, card.width, card.height);
        const renderer = new Gsk.CairoRenderer();
        renderer.realize_for_display(Gdk.Display.get_default());
        const texture = renderer.render_texture(snapshot.to_node(), rect(w * SCALE, h * SCALE));
        texture.save_to_png(out);
        renderer.unrealize();
    }
    const answer = { overflow: card.overflow(), notes, cut: [...cutLabels(card.root)].slice(0, 20), width: w * SCALE, height: h * SCALE };
    card.close();
    return answer;
}

// Labels that end in "..." because they do not fit.
function* cutLabels(w) {
    if (w instanceof Gtk.Label && w.get_mapped() && w.ellipsize !== Pango.EllipsizeMode.NONE && w.get_layout().is_ellipsized()) yield w.label;
    for (let c = w.get_first_child(); c; c = c.get_next_sibling()) yield* cutLabels(c);
}

runMain(async () => {
    const spec = JSON.parse(await readAll(stdin(), 4 * 1024 * 1024));
    if (!Gtk.init_check()) throw new Error('GTK found no display to draw on');
    const dark = spec.scheme === 'dark';
    const settings = Gtk.Settings.get_default();
    if (spec.font) settings.gtk_font_name = spec.font;
    settings.gtk_xft_dpi = Math.round(96 * 1024 * spec.textSize);
    if (spec.icons) settings.gtk_icon_theme_name = spec.icons;
    settings.gtk_enable_animations = false;
    // The memory backend of this process, never the user's settings.
    Gio.Settings.new('org.gnome.desktop.interface').set_string('color-scheme', dark ? 'prefer-dark' : 'prefer-light');
    if ('gtk_interface_color_scheme' in settings) settings.gtk_interface_color_scheme = dark ? Gtk.InterfaceColorScheme.DARK : Gtk.InterfaceColorScheme.LIGHT;
    else settings.gtk_application_prefer_dark_theme = dark;
    const watches = installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent: true, asBlurred: true, minAlpha: READING_MIN_ALPHA });
    const window = new Gtk.Window({ decorated: false, css_classes: ['workspace-widget-window'] });
    window.present();
    const widget = widgetAt(spec.dir, spec.id);
    for (const job of spec.jobs) print(JSON.stringify(await picture(window, spec, widget, job)));
    window.destroy();
    return watches ? 0 : 1;
});
