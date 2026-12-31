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
// An AppImage has no entry in any menu.
const imagesDir = GLib.build_filenamev([GLib.get_home_dir(), 'Applications']);
GLib.mkdir_with_parents(imagesDir, 0o700);
GLib.file_set_contents(GLib.build_filenamev([imagesDir, 'Delta.AppImage']), '');
const facePath = GLib.build_filenamev([GLib.get_home_dir(), '.face']);
const clear = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, true, 8, 64, 64);
clear.fill(0);
clear.savev(facePath, 'png', [], []);

Gtk.init();
const launched = [];
const cleanups = [];
let barChanged = () => {};
const ctx = {
    Gtk, Gdk, Gio, GLib,
    barEdge: 'bottom', barSize: 40, barFill: true, barMargin: {},
    settings: { style: 'columns', label: 'Start', favorites: ['gamma', 'alpha', 'missing'] },
    connect: (obj, signal, cb) => obj.connect(signal, cb),
    timeoutAdd: (ms, cb) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, cb),
    timeoutRemove: (id) => GLib.source_remove(id),
    onBarChanged: (cb) => { barChanged = cb; },
    onCleanup: (cb) => cleanups.push(cb),
    launchApp: (info) => launched.push(info.get_id()),
    logError: (e, message) => { throw new Error(`${message}: ${e}`); },
};
const { enable } = await import('../extensions/app-menu@workspace/extension.js');
const { POPOVER_CLASSES } = await import('../../workspace-theme/contract.js');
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
const drawn = () => GdkPixbuf.Pixbuf.new_from_stream(
    Gio.MemoryInputStream.new_from_bytes(face.get_paintable().save_to_png_bytes()), null);
// The computer's own picture of this user comes first. Then these two are not on show.
const ownFace = !GLib.file_test(`/var/lib/AccountsService/icons/${GLib.get_user_name()}`, GLib.FileTest.EXISTS);
if (ownFace) {
    check('and the menu shows through its clear parts', drawn().has_alpha && drawn().get_pixels()[3] === 0);
    // Red over blue, stored lying down like a phone does, with a note to turn it.
    const lying = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, 128, 64);
    lying.fill(0xff0000ff);
    lying.new_subpixbuf(64, 0, 64, 64).fill(0x0000ffff);
    lying.savev(facePath, 'jpeg', [], []);
    const data = GLib.file_get_contents(facePath)[1];
    const note = [0xff, 0xe1, 0, 34, 0x45, 0x78, 0x69, 0x66, 0, 0, 0x49, 0x49, 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0];
    GLib.file_set_contents(facePath, new Uint8Array([...data.subarray(0, 2), ...note, ...data.subarray(2)]));
}

row('All apps').emit('clicked');
await until('all apps come with their letters',
    () => ['A', 'Alpha', 'B', 'Beta', 'D', 'Delta', 'G', 'Gamma'].every((t) => texts(pages.get_child_by_name('all')).includes(t)));
row('Back').emit('clicked');
check('and back', pages.get_visible_child_name() === 'pinned' && !!row('All apps'));

const search = one((w) => w instanceof Gtk.SearchEntry);
search.set_text('delta');
await until('a search finds an AppImage', () => pages.get_visible_child_name() === 'all'
    && texts(pages.get_child_by_name('all')).join() === 'Delta');
search.set_text('beta');
await until('a search lists its matches', () => pages.get_visible_child_name() === 'all'
    && texts(pages.get_child_by_name('all')).join() === 'Beta');
search.emit('activate');
check('Enter starts the first one', launched.join() === 'beta.desktop');
await until('and closes the menu', () => !menu.get_visible());
await wait(100);
check('a closed menu holds no apps', all(menu, (w) => w.has_css_class('start-app')).every((w) => !['Gamma', 'Alpha'].includes(
    all(w, (l) => l instanceof Gtk.Label)[0].get_label())));

// A theme that styles the menu by one of its classes means the menu, not the square around it.
const themed = () => menu.get_css_classes().filter((c) => c.startsWith('start-'));
const inContract = () => themed().every((c) => POPOVER_CLASSES.includes(c));
check('its classes are in the theme contract', themed().length === 2 && inContract());
ctx.barEdge = 'top';
button.emit('clicked');
await until('it opens on a bar at the top', () => menu.get_visible());
check('also on a bar at the top', menu.has_css_class('start-on-top') && themed().length === 2 && inContract());
if (ownFace) {
    const at = (y) => drawn().get_pixels().subarray(y * drawn().rowstride + 4 * (drawn().width >> 1)).subarray(0, 3).join();
    await until('a new picture shows', () => at(4) !== '0,0,0');
    check(`and stands upright: ${at(4)} over ${at(drawn().height - 5)}`, /^2\d\d,\d+,\d+$/.test(at(4)) && /,2\d\d$/.test(at(drawn().height - 5)));
}
menu.popdown();

// The same button on a bar that does not reach the corners, and on a side bar.
ctx.barEdge = 'bottom';
ctx.barFill = false;
button.emit('clicked');
await until('it opens again', () => menu.get_visible() && pinned() === 'Gamma,Alpha');
check('with a gap on a bar that does not fill its edge', !menu.has_css_class('start-on-bottom') && menu.halign === Gtk.Align.FILL);
menu.popdown();
ctx.barEdge = 'left';
barChanged();
check('a side bar has no room for the word', !button.has_css_class('start-labelled'));

for (const cleanup of cleanups) cleanup();
window.destroy();
print('start-menu: ok');
