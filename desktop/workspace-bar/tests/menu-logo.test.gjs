// The menu buttons show the Workspace mark, whatever icon theme is installed.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/menu-logo.test.gjs
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';

const tree = Gio.File.new_for_uri(import.meta.url).resolve_relative_path('../../..');
const read = (path) => new TextDecoder().decode(tree.get_child(path).load_contents(null)[1]);
const check = (ok, message) => { if (!ok) throw new Error(message); };

for (const id of ['app-menu', 'dash']) {
    const text = read(`workspace-bar/extensions/${id}@workspace/extension.js`);
    check(text.includes("'workspace-logo-symbolic'") && !text.includes('start-here'),
        `${id} must use our own mark`);
}
if (Gtk.init_check()) {
    for (const name of ['Adwaita', 'hicolor', 'no-such-theme']) {
        const theme = new Gtk.IconTheme({ theme_name: name });
        theme.add_search_path(tree.get_child('workspace-theme/icons').get_path());
        const icon = theme.lookup_icon('workspace-logo-symbolic', null, 24, 1, Gtk.TextDirection.NONE, 0);
        check(icon.get_file()?.get_path()?.startsWith(tree.get_path()), `${name}: wrong icon file`);
    }
} else {
    check(GLib.file_test(tree.get_child('workspace-theme/icons/hicolor/symbolic/apps/workspace-logo-symbolic.svg').get_path(),
        GLib.FileTest.EXISTS), 'the mark is missing');
    print('no display, checked the files only');
}
print('menu-logo: ok');
