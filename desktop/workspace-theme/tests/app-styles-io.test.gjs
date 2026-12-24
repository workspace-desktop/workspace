// Puts the optional app styles in place in a temporary home and takes them away
// again. The home must come back byte for byte, folders included.
// Run: GSETTINGS_BACKEND=memory gjs -m desktop/workspace-theme/tests/app-styles-io.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { findConflicts, sandboxGtkTheme, stylePaths, stylesInPlace, syncAppStyles } from '../app-styles-io.js';

if (GLib.getenv('GSETTINGS_BACKEND') !== 'memory') {
    printerr('Set GSETTINGS_BACKEND=memory, so this test cannot reach your own settings.');
    System.exit(2);
}
const join = (...parts) => GLib.build_filenamev(parts);
function check(ok, message) {
    if (!ok) throw new Error(message);
}
const same = (a, b, message) => check(a === b, `${message}\n--- got\n${a}\n--- wanted\n${b}`);

const schema = Gio.SettingsSchemaSource.get_default()?.lookup('org.gnome.desktop.interface', true);
if (!schema) {
    print('app-styles-io: skipped, no GNOME settings schemas here');
    System.exit(0);
}
const settings = new Gio.Settings({ settings_schema: schema });
const noEnv = () => null;

function put(path, text) {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
    GLib.file_set_contents(path, text);
}
const text = (path) => new TextDecoder().decode(GLib.file_get_contents(path)[1]);
const there = (path) => GLib.file_test(path, GLib.FileTest.EXISTS);

// Every folder, link and file under `dir` with its content, as one string.
function snapshot(dir, base = dir) {
    const out = [];
    const list = Gio.File.new_for_path(dir)
        .enumerate_children('standard::*,unix::mode', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
    for (let i = list.next_file(null); i; i = list.next_file(null)) {
        const path = join(dir, i.get_name());
        const name = `${path.slice(base.length)} ${i.get_attribute_uint32('unix::mode').toString(8)}`;
        if (i.get_file_type() === Gio.FileType.DIRECTORY) out.push(`${name} dir`, ...snapshot(path, base).split('\n').filter(Boolean));
        else if (i.get_file_type() === Gio.FileType.SYMBOLIC_LINK) out.push(`${name} -> ${i.get_symlink_target()}`);
        else out.push(`${name} ${GLib.base64_encode(GLib.file_get_contents(path)[1])}`);
    }
    return out.sort().join('\n');
}

// The desktop that runs the test can have its own.
for (const name of ['QT_QPA_PLATFORMTHEME', 'QT_STYLE_OVERRIDE']) GLib.unsetenv(name);
const roots = [];
function home({ qt6ct = true } = {}) {
    const root = GLib.dir_make_tmp('app-styles-XXXXXX');
    roots.push(root);
    const plugins = join(root, 'plugins');
    GLib.mkdir_with_parents(plugins, 0o755);
    if (qt6ct) put(join(plugins, 'platformthemes', 'libqt6ct.so'), '');
    const paths = stylePaths({
        config: join(root, 'config'), data: join(root, 'data'), state: join(root, 'state'),
        pluginDirs: [plugins], themeDirs: [join(root, 'data', 'themes')],
    });
    return { root, paths };
}
const sync = (paths, over = {}) => syncAppStyles({
    gtk: true, qt: true, themeCss: '', dark: true, accent: '#ed5b00', settings, paths, ...over,
});
const off = { gtk: false, qt: false };

function remove(path) {
    const file = Gio.File.new_for_path(path);
    if (file.query_file_type(Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null) === Gio.FileType.DIRECTORY) {
        const list = file.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        for (let i = list.next_file(null); i; i = list.next_file(null)) remove(join(path, i.get_name()));
    }
    file.delete(null);
}

// Writes `what` to `path` while the styles are written: the record is saved after
// the look at each file and before the writes. Switching GTK on saves it twice
// before Qt has its turn, `skip` leaves those out.
function during(paths, path, over, { skip = 0, what = 'mine' } = {}) {
    const save = GLib.file_set_contents;
    let saves = 0;
    GLib.file_set_contents = (file, content) => {
        save.call(GLib, file, content);
        if (file === paths.record && saves++ === skip) put(path, what);
    };
    try {
        sync(paths, over);
    } finally {
        GLib.file_set_contents = save;
    }
    check(saves > skip, 'nothing was written');
}

const cases = {
    'an empty home comes back empty': () => {
        const { root, paths } = home();
        settings.reset('gtk-theme');
        const before = snapshot(root);
        sync(paths);
        same(settings.get_string('gtk-theme'), 'Workspace-dark', 'the GTK theme follows the dark scheme');
        check(text(paths.gtk4).includes('libadwaita.css'), 'the import is there');
        check(text(paths.adwCss).includes('#ed5b00'), 'the accent is in the GTK file');
        check(text(paths.qtEnv).includes('qt6ct'), 'the login variable is there');
        check(/general="[^"]+,\d+"/.test(text(paths.qtConf)), `Qt gets the font\n${text(paths.qtConf)}`);
        settings.set_string('font-name', 'Inter Semi-Bold 13');
        sync(paths);
        check(text(paths.qtConf).includes('general="Inter,13"'), 'Qt follows a new font');
        check(stylesInPlace(paths), 'the record is there');
        sync(paths, { dark: false, accent: '#3584e4' });
        same(settings.get_string('gtk-theme'), 'Workspace', 'the GTK theme follows the light scheme');
        check(text(paths.adwCss).includes('#3584e4'), 'a new accent is written');
        check(text(paths.qtColors).includes('#ff3584e4'), 'Qt gets the new accent');
        sync(paths, off);
        same(snapshot(root), before, 'the home is not what it was');
        check(settings.get_user_value('gtk-theme') === null, 'gtk-theme is unset again');
    },
    'a theme the user chose comes back': () => {
        const { root, paths } = home();
        settings.set_string('gtk-theme', 'cachyos-nord');
        put(join(paths.config, 'gtk-4.0', 'settings.ini'), '[Settings]\ngtk-font-name=Inter 11\n');
        put(join(paths.data, 'themes', 'Mine', 'index.theme'), 'x');
        put(join(paths.config, 'environment.d', '10-mine.conf'), 'EDITOR=vi\n');
        const before = snapshot(root);
        sync(paths);
        same(sandboxGtkTheme(settings.get_string('gtk-theme'), paths), 'cachyos-nord', 'Flatpak apps hear the old theme');
        sync(paths, off);
        same(snapshot(root), before, 'the home is not what it was');
        same(settings.get_string('gtk-theme'), 'cachyos-nord', 'the old theme is back');
    },
    'files of the user are kept': () => {
        const { root, paths } = home();
        settings.set_string('gtk-theme', 'Adwaita');
        put(paths.gtk4, 'window { color: red; }');
        put(paths.gtk3Ini, '[Settings]\ngtk-theme-name=cachyos-nord');
        put(paths.qtConf, '[Appearance]\nstyle=Breeze\n');
        const before = snapshot(root);
        const found = findConflicts(paths, { env: noEnv });
        check(found.gtk4 && found.gtk3 === 'settings' && found.qt === 'conf', `found ${JSON.stringify(found)}`);
        sync(paths);
        same(text(paths.gtk4), 'window { color: red; }', 'gtk.css was touched');
        same(text(paths.qtConf), '[Appearance]\nstyle=Breeze\n', 'qt6ct.conf was touched');
        same(settings.get_string('gtk-theme'), 'Adwaita', 'gtk-theme was touched');
        check(!there(paths.qtEnv), 'no login variable');
        sync(paths, off);
        same(snapshot(root), before, 'the home is not what it was');
    },
    'a link to a missing file is the user\'s too': () => {
        const { root, paths } = home();
        GLib.mkdir_with_parents(GLib.path_get_dirname(paths.gtk4), 0o755);
        Gio.File.new_for_path(paths.gtk4).make_symbolic_link('/nonexistent/gtk.css', null);
        const before = snapshot(root);
        check(findConflicts(paths, { env: noEnv }).gtk4, 'the link counts');
        sync(paths);
        sync(paths, off);
        same(snapshot(root), before, 'the link changed');
    },
    'lines added to our file stay': () => {
        const { paths } = home();
        sync(paths, { qt: false });
        GLib.file_set_contents(paths.gtk4, `${text(paths.gtk4)}button { color: red; }\n`);
        sync(paths, { qt: false, accent: '#3584e4' });
        sync(paths, off);
        same(text(paths.gtk4), 'button { color: red; }\n', 'only our lines go');
    },
    'a theme picked after ours stays': () => {
        const { paths } = home();
        settings.reset('gtk-theme');
        sync(paths, { qt: false });
        settings.set_string('gtk-theme', 'Nordic');
        same(findConflicts(paths, { gtkTheme: 'Nordic', env: noEnv }).gtk3, 'setting', 'the row says so');
        sync(paths, { qt: false, dark: false });
        same(settings.get_string('gtk-theme'), 'Nordic', 'we do not take it back');
        sync(paths, off);
        same(settings.get_string('gtk-theme'), 'Nordic', 'and switching off keeps it');
    },
    'a theme folder called Workspace is not ours': () => {
        const { root, paths } = home();
        put(join(paths.themes.light, 'gtk-3.0', 'gtk.css'), 'mine');
        for (const ini of ['', '[Settings]\ngtk-theme-name=Workspace\n']) {
            put(paths.gtk3Ini, ini);
            const before = snapshot(root);
            same(findConflicts(paths, { env: noEnv }).gtk3, 'folder', 'the row says so');
            sync(paths, { qt: false });
            sync(paths, off);
            same(snapshot(root), before, 'the folder was touched');
        }
    },
    'Qt needs qt6ct and no choice of the user': () => {
        const { root, paths } = home({ qt6ct: false });
        const before = snapshot(root);
        same(findConflicts(paths, { env: noEnv }).qt, 'missing', 'qt6ct is missing');
        sync(paths, { gtk: false });
        same(snapshot(root), before, 'something was written');
        const full = home().paths;
        same(findConflicts(full, { env: (k) => (k === 'QT_STYLE_OVERRIDE' ? 'kvantum' : null) }).qt, 'env', 'an override counts');
        same(findConflicts(full, { env: (k) => (k === 'QT_QPA_PLATFORMTHEME' ? 'kde' : null) }).qt, 'env', 'a platform counts');
        same(findConflicts(full, { env: (k) => (k === 'QT_QPA_PLATFORMTHEME' ? 'xdgdesktopportal' : null) }).qt, '', 'ours does not');
        put(join(full.config, 'environment.d', 'qt.conf'), 'QT_QPA_PLATFORMTHEME=kde\n');
        same(findConflicts(full, { env: noEnv }).qt, 'env', 'a login file counts');
    },
    'qt6ct that was uninstalled later is cleaned up': () => {
        const { root, paths } = home();
        sync(paths, { gtk: false });
        const plugin = join(root, 'plugins', 'platformthemes', 'libqt6ct.so');
        GLib.unlink(plugin);
        sync(paths, { gtk: false });
        check(!there(paths.qtEnv) && !there(paths.qtConf) && !stylesInPlace(paths), 'the variable is still there');
    },
    'GTK goes off and on again while Qt stays': () => {
        const { paths } = home();
        sync(paths);
        sync(paths, { gtk: false });
        check(!there(paths.themes.light) && there(paths.qtConf), 'the GTK folders are still there');
        sync(paths);
        check(there(paths.adwCss), 'GTK did not come back');
    },
    'Qt files of the user are kept': () => {
        for (const [file, why] of [['qtColors', 'conf'], ['qtEnv', 'env']]) {
            const { root, paths } = home();
            put(paths[file], 'mine');
            const before = snapshot(root);
            same(findConflicts(paths, { env: noEnv }).qt, why, 'the row says so');
            sync(paths, { gtk: false });
            sync(paths, off);
            same(snapshot(root), before, `${file} was touched`);
        }
    },
    'a Qt install that stopped halfway can be undone': () => {
        const { root, paths } = home();
        GLib.mkdir_with_parents(paths.config, 0o755);
        const before = snapshot(root);
        // A file where the folder has to go.
        put(join(paths.config, 'environment.d'), '');
        sync(paths, { gtk: false });
        check(there(paths.qtConf) && !there(paths.qtEnv), 'it did not stop halfway');
        GLib.unlink(join(paths.config, 'environment.d'));
        sync(paths, { gtk: false });
        check(there(paths.qtEnv), 'the next try does not finish it');
        sync(paths, off);
        same(snapshot(root), before, 'something is left');
    },
    'a GTK install that stopped halfway leaves nothing': () => {
        const { root, paths } = home();
        // A file where the folder of the last one has to go.
        put(join(paths.config, 'gtk-4.0'), '');
        const before = snapshot(root);
        sync(paths, { qt: false });
        check(there(paths.adwCss) && !there(paths.gtk4), 'it did not stop halfway');
        check(JSON.parse(text(paths.record)).made.includes(paths.themes.dark), 'the folders are not in the record');
        sync(paths, off);
        same(snapshot(root), before, 'something is left');
    },
    'updates that fail twice do not lose our Qt file': () => {
        const { paths } = home();
        sync(paths, { gtk: false });
        // A file where the folder of the colors has to go.
        const colors = GLib.path_get_dirname(paths.qtColors);
        GLib.unlink(paths.qtColors);
        GLib.rmdir(colors);
        put(colors, '');
        for (const size of [14, 15]) {
            settings.set_string('font-name', `Inter ${size}`);
            sync(paths, { gtk: false });
        }
        GLib.unlink(colors);
        sync(paths, off);
        check(!there(paths.qtConf) && !there(paths.qtEnv), 'our file stayed');
    },
    'a closed folder keeps the record for the next try': () => {
        const { paths } = home();
        sync(paths, { gtk: false });
        const colors = GLib.path_get_dirname(paths.qtColors);
        GLib.chmod(colors, 0);
        sync(paths, off);
        check(there(paths.record), 'the record is gone');
        GLib.chmod(colors, 0o755);
        sync(paths, off);
        check(!there(paths.qtColors) && !there(paths.record), 'our file stayed');
    },
    'a file of ours that somebody changed is theirs': () => {
        const { paths } = home();
        const mine = [paths.qtColors, join(paths.themes.dark, 'gtk-3.0', 'gtk.css')];
        sync(paths);
        for (const path of mine) GLib.file_set_contents(path, 'mine');
        same(findConflicts(paths, { env: noEnv }).qt, 'conf', 'the row says so');
        for (let i = 0; i < 2; i++) sync(paths, { accent: '#3584e4' });
        for (const path of mine) same(text(path), 'mine', `${path} was overwritten`);
        check(text(paths.adwCss).includes('#3584e4'), 'the other files stopped following');
        sync(paths, off);
        for (const path of mine) same(text(path), 'mine', `${path} was removed`);
        check(!there(paths.adwCss) && !there(paths.qtConf) && !there(paths.record), 'our other files stayed');
    },
    'a closed theme folder is not taken for an empty one': () => {
        const { root, paths } = home();
        put(join(paths.themes.light, 'gtk-3.0', 'gtk.css'), 'mine');
        const before = snapshot(root);
        const themes = GLib.path_get_dirname(paths.themes.light);
        GLib.chmod(themes, 0);
        sync(paths, { qt: false });
        GLib.chmod(themes, 0o755);
        sync(paths, { qt: false });
        same(snapshot(root), before, 'the folder was touched');
    },
    'a closed qt6ct folder keeps the record for the next try': () => {
        const { root, paths } = home();
        const before = snapshot(root);
        sync(paths, { gtk: false });
        const conf = GLib.path_get_dirname(paths.qtConf);
        GLib.chmod(conf, 0);
        sync(paths, off);
        check(there(paths.record), 'the record is gone');
        GLib.chmod(conf, 0o755);
        sync(paths, off);
        same(snapshot(root), before, 'the home is not what it was');
    },
    'an edit that comes in while the styles are written stays': () => {
        const { root, paths } = home();
        sync(paths);
        const css = join(paths.themes.light, 'gtk-3.0', 'gtk.css');
        during(paths, css, { qt: false, accent: '#3584e4' });
        same(text(css), 'mine', 'the GTK edit is gone');
        sync(paths, { accent: '#3584e4' });
        during(paths, paths.qtConf, { gtk: true, accent: '#e01b24' }, { skip: 2 });
        same(text(paths.qtConf), 'mine', 'the qt6ct edit is gone');
        sync(paths, off);
        same(text(css) + text(paths.qtConf), 'minemine', 'switching off removed an edit');
        check(!there(paths.adwCss) && !there(paths.qtColors) && !there(paths.record), `files of ours are left\n${snapshot(root)}`);
    },
    'a closed theme folder does not hide the next one': () => {
        const { paths } = home();
        const [closed, open] = ['closed', 'open'].map((name) => join(paths.data, name));
        for (const dir of [closed, open]) put(join(dir, 'adw-gtk3', 'gtk-3.0', 'gtk.css'), '');
        paths.themeDirs = [closed, open];
        GLib.chmod(closed, 0);
        sync(paths, { qt: false });
        GLib.chmod(closed, 0o755);
        const css = text(join(paths.themes.light, 'gtk-3.0', 'gtk.css'));
        check(css.includes('/open/') && !css.includes('/closed/'), `the wrong theme is the base\n${css}`);
    },
    'an empty file that comes in while the styles are written stays': () => {
        for (const [pick, over] of [
            [(p) => join(p.themes.light, 'gtk-3.0', 'gtk.css'), { qt: false }],
            [(p) => p.qtColors, { gtk: false }],
            [(p) => p.qtConf, { gtk: false }],
        ]) {
            const { paths } = home();
            const path = pick(paths);
            during(paths, path, over, { what: '' });
            same(text(path), '', `${path} was replaced`);
            sync(paths, off);
            check(there(path), `${path} was removed`);
        }
    },
    'the list of files in an older record still works': () => {
        const { root, paths } = home();
        const before = snapshot(root);
        sync(paths);
        const record = JSON.parse(text(paths.record));
        record.gtk.files = Object.keys(record.gtk.files);
        delete record.qt.colors;
        GLib.file_set_contents(paths.record, JSON.stringify(record));
        // It has no checksums, so an empty file counts as ours too.
        for (const path of [paths.adwCss, paths.qtColors]) GLib.file_set_contents(path, '');
        sync(paths, { accent: '#3584e4' });
        check(text(paths.adwCss).includes('#3584e4'), 'the files stopped following');
        check(text(paths.qtColors).length > 0, 'the Qt colours stopped following');
        sync(paths, off);
        same(snapshot(root), before, 'the home is not what it was');
    },
    'a broken record harms nothing': () => {
        const { root, paths } = home();
        put(join(root, 'data', 'precious'), 'keep');
        put(paths.record, JSON.stringify({
            gtk: { before: null, gtk3: false, files: [join(root, 'data', 'precious'), join(paths.themes.light, '..', '..', 'precious')] },
            made: [join(root, 'data')],
        }));
        sync(paths, off);
        same(text(join(root, 'data', 'precious')), 'keep', 'a file outside our folders was removed');
    },
};

let failed = 0;
for (const [name, run] of Object.entries(cases)) {
    try {
        run();
        print(`ok   ${name}`);
    } catch (e) {
        failed++;
        printerr(`FAIL ${name}: ${e.message}\n${e.stack}`);
    }
}
for (const root of roots) remove(root);
print(failed ? `app-styles-io: ${failed} failed` : 'app-styles-io: ok');
System.exit(failed ? 1 : 0);
