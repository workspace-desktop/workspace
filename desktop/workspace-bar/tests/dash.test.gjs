// The dash: which apps it lists, how it orders them, and that it holds none while closed.
// Run: python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/dash.test.gjs
import Gdk from 'gi://Gdk?version=4.0';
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
const folder = (...parts) => {
    const dir = GLib.build_filenamev(parts);
    GLib.mkdir_with_parents(dir, 0o700);
    return dir;
};
const appsDir = folder(GLib.get_user_data_dir(), 'applications');
for (const [id, name, more] of [
    ['notes', 'Zephyr Notes', ''],
    ['about', 'Aardvark', 'Comment=Zephyr is only in this text\n'],
]) {
    GLib.file_set_contents(GLib.build_filenamev([appsDir, `${id}.desktop`]),
        `[Desktop Entry]\nType=Application\nName=${name}\nExec=true\n${more}`);
}
// An AppImage has no entry in any menu.
GLib.file_set_contents(GLib.build_filenamev([folder(GLib.get_home_dir(), 'Applications'), 'Quokka.AppImage']), '');

Gtk.init();
const launched = [];
const cleanups = [];
const ctx = {
    Gtk, Gdk, Gio, GLib,
    barEdge: 'left', barSize: 48, barFill: true, barMargin: {}, settings: { width: 500, height: 400 },
    connect: (obj, signal, cb) => obj.connect(signal, cb),
    onBarChanged: () => {},
    onCleanup: (cb) => cleanups.push(cb),
    launchApp: (info) => launched.push(info.get_id()),
    logError: (e, message) => { throw new Error(`${message}: ${e}`); },
};
const { enable } = await import('../extensions/dash@workspace/extension.js');
const { widget } = enable(ctx);
// GTK closes a popover without enough room beside its button, so the button sits in a corner.
widget.set_halign(Gtk.Align.START);
widget.set_valign(Gtk.Align.START);
const window = new Gtk.Window({ child: widget, default_width: 200, default_height: 600 });
window.present();

const all = (w, test, found = []) => {
    if (test(w)) found.push(w);
    for (let c = w.get_first_child(); c; c = c.get_next_sibling()) all(c, test, found);
    return found;
};
const button = all(widget, (w) => w instanceof Gtk.Button)[0];
const dash = all(widget, (w) => w instanceof Gtk.Popover)[0];
const search = all(dash, (w) => w instanceof Gtk.SearchEntry)[0];
const tiles = () => all(dash, (w) => w.has_css_class('dash-cell'))
    .map((cell) => all(cell, (l) => l instanceof Gtk.Label)[0].get_label());

await until('the button shows', () => button.get_mapped() && button.get_width() > 0);
button.emit('clicked');
await until('the dash opens', () => dash.get_mapped() && dash.get_width() > 0);
search.set_text('quokka');
await until('a search finds an AppImage', () => tiles().join() === 'Quokka');
search.set_text('zephyr');
await until('an app with the word in its name goes first', () => tiles().join() === 'Zephyr Notes,Aardvark');
search.emit('activate');
check('Enter starts the first one', launched.join() === 'notes.desktop');
await until('and closes the dash', () => !dash.get_visible());
await until('a closed dash holds no apps', () => tiles().length === 0);

for (const cleanup of cleanups) cleanup();
window.destroy();
print('dash: ok');
