// The two-column start menu on a taskbar: what it shows, what a search starts, and
// that it holds nothing while it is closed.
// Run: python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/start-menu.test.gjs
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';

const check = (label, ok) => {
    if (!ok) throw new Error(label);
    print(`ok - ${label}`);
};
const wait = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    done();
    return GLib.SOURCE_REMOVE;
}));
const until = async (label, ready) => {
    for (let i = 0; i < 100 && !ready(); i++) await wait(50);
    check(label, ready());
};

const root = GLib.getenv('WORKSPACE_TEST_ROOT');
if (!root || !GLib.get_home_dir().startsWith(root)) throw new Error('run it through private-buses.py');
const appsDir = GLib.build_filenamev([GLib.get_user_data_dir(), 'applications']);
GLib.mkdir_with_parents(appsDir, 0o700);
for (const name of ['Alpha', 'Beta', 'Gamma']) {
    GLib.file_set_contents(GLib.build_filenamev([appsDir, `${name.toLowerCase()}.desktop`]),
        `[Desktop Entry]\nType=Application\nName=${name}\nExec=true\n`);
}
const clear = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, true, 8, 64, 64);
clear.fill(0);
clear.savev(GLib.build_filenamev([GLib.get_home_dir(), '.face']), 'png', [], []);

Gtk.init();
const launched = [];
const cleanups = [];
let barChanged = () => {};
const ctx = {
    Gtk, Gdk, Gio, GLib,
    barEdge: 'bottom', barSize: 40, barFill: true, barMargin: {},
    settings: { style: 'columns', label: 'Start', favorites: ['gamma', 'alpha', 'missing'] },
    connect: (obj, signal, cb) => obj.connect(signal, cb),
    onBarChanged: (cb) => { barChanged = cb; },
    onCleanup: (cb) => cleanups.push(cb),
    launchApp: (info) => launched.push(info.get_id()),
    logError: (e, message) => { throw new Error(`${message}: ${e}`); },
};
const { enable } = await import('../extensions/app-menu@workspace/extension.js');
const { widget: button } = enable(ctx);
const window = new Gtk.Window({ child: button, default_width: 800, default_height: 40 });
window.present();

const all = (w, test, found = []) => {
    if (test(w)) found.push(w);
    for (let c = w.get_first_child(); c; c = c.get_next_sibling()) all(c, test, found);
    return found;
};
const menu = all(button, (w) => w instanceof Gtk.Popover)[0];
const one = (test) => all(menu, test)[0];
const pages = one((w) => w instanceof Gtk.Stack);
const texts = (w) => all(w, (l) => l instanceof Gtk.Label && l.get_mapped()).map((l) => l.get_label());
const pinned = () => texts(pages.get_child_by_name('pinned')).join();
const row = (text) => one((w) => w instanceof Gtk.Button && w.get_mapped() && texts(w).includes(text));

check('the button carries its word', texts(button)[0] === 'Start' || button.has_css_class('start-labelled'));
button.emit('clicked');
await until('the menu opens with the pinned apps in their order', () => pinned() === 'Gamma,Alpha');
check('it sits on the bar', menu.has_css_class('start-on-bottom') && menu.halign === Gtk.Align.START);
const face = one((w) => w.has_css_class('start-face'));
await until('the user picture shows', () => face.get_paintable() instanceof Gdk.MemoryTexture);
const drawn = GdkPixbuf.Pixbuf.new_from_stream(
    Gio.MemoryInputStream.new_from_bytes(face.get_paintable().save_to_png_bytes()), null);
check('and the menu shows through its clear parts', drawn.has_alpha && drawn.get_pixels()[3] === 0);

row('All apps').emit('clicked');
await until('all apps come with their letters',
    () => ['A', 'Alpha', 'B', 'Beta', 'G', 'Gamma'].every((t) => texts(pages.get_child_by_name('all')).includes(t)));
row('Back').emit('clicked');
check('and back', pages.get_visible_child_name() === 'pinned' && !!row('All apps'));

const search = one((w) => w instanceof Gtk.SearchEntry);
search.set_text('beta');
await until('a search lists its matches', () => pages.get_visible_child_name() === 'all'
    && texts(pages.get_child_by_name('all')).join() === 'Beta');
search.emit('activate');
check('Enter starts the first one', launched.join() === 'beta.desktop');
await until('and closes the menu', () => !menu.get_visible());
await wait(100);
check('a closed menu holds no apps', all(menu, (w) => w.has_css_class('start-app')).every((w) => !['Gamma', 'Alpha'].includes(
    all(w, (l) => l instanceof Gtk.Label)[0].get_label())));

// The same button on a bar that does not reach the corners, and on a side bar.
ctx.barFill = false;
button.emit('clicked');
await until('it opens again', () => pinned() === 'Gamma,Alpha');
check('with a gap on a bar that does not fill its edge', !menu.has_css_class('start-on-bottom') && menu.halign === Gtk.Align.FILL);
menu.popdown();
ctx.barEdge = 'left';
barChanged();
check('a side bar has no room for the word', !button.has_css_class('start-labelled'));

for (const cleanup of cleanups) cleanup();
window.destroy();
print('start-menu: ok');
