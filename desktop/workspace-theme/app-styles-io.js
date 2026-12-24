// Puts the optional styles for other GTK and Qt apps in place and takes them
// away again (app-styles.js makes their text). workspace-portal runs this, because it
// already follows config.json and the color scheme. Settings only asks
// findConflicts() what to say in its rows.
//
// The user's own files are never changed. Workspace writes files of its own and
// adds three things outside its own folders: gtk-4.0/gtk.css when there is none,
// the gtk-theme setting, and qt6ct.conf with a login variable when there is
// none. A record in the state folder holds what was there before, which folders
// were made and a checksum of each file Workspace wrote. A file that somebody
// changed since is theirs: it is neither updated nor removed.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import {
    appPalette, gtk3Css, gtk4ThemeCss, libadwaitaCss, qt6ctConf, qtColors,
} from './app-styles.js';

const NOFOLLOW = Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS;
const MARK = 'Workspace wrote this. Turn it off in Settings, Appearance, Other apps.';
const join = (...parts) => GLib.build_filenamev(parts);
const isMissing = (e) => [Gio.IOErrorEnum.NOT_FOUND, Gio.IOErrorEnum.NOT_DIRECTORY].some((code) => e.matches(Gio.IOErrorEnum, code));

// A dangling link counts as there: it is the user's. So does a file that cannot
// be looked at, such as one in a closed folder.
function exists(path) {
    try {
        Gio.File.new_for_path(path).query_info('standard::type', NOFOLLOW, null);
        return true;
    } catch (e) {
        return !isMissing(e);
    }
}

// The text of a file, or null when there is none. Any other error is thrown:
// a file that cannot be read now may still be there later.
function load(path) {
    try {
        return new TextDecoder().decode(Gio.File.new_for_path(path).load_contents(null)[1]);
    } catch (e) {
        if (isMissing(e)) return null;
        throw e;
    }
}

function read(path) {
    try {
        return load(path);
    } catch (e) {
        return null;
    }
}

const sum = (text) => GLib.compute_checksum_for_string(GLib.ChecksumType.SHA256, text, -1);
// Whether `text` is one that Workspace wrote. Older records have no checksums
// and say `null`.
const isOurs = (text, sums) => sums === null || text !== null && Array.isArray(sums) && sums.includes(sum(text));

// The text of a file that Workspace may replace: undefined when there is none,
// null when it is somebody else's or cannot be read.
function own(path, sums) {
    const text = read(path);
    if (text === null) return exists(path) ? null : undefined;
    return isOurs(text, sums) ? text : null;
}

// The checksums of the text that is there and of the new one. A file that is not
// there has none, so an empty one that somebody adds later is not taken for ours.
const sumsOf = (...texts) => texts.filter((text) => text !== undefined).map(sum);

/** Every path in use. Tests pass their own folders. */
export function stylePaths({
    config = GLib.get_user_config_dir(), data = GLib.get_user_data_dir(), state = GLib.get_user_state_dir(),
    pluginDirs = null, themeDirs = null,
} = {}) {
    const theme = (name) => join(data, 'themes', name);
    return {
        config, data,
        record: join(state, 'workspace', 'app-styles.json'),
        themes: { light: theme('Workspace'), dark: theme('Workspace-dark') },
        adwCss: join(data, 'themes', 'Workspace', 'libadwaita.css'),
        gtk4: join(config, 'gtk-4.0', 'gtk.css'),
        gtk3Ini: join(config, 'gtk-3.0', 'settings.ini'),
        qtColors: join(data, 'qt6ct', 'colors', 'Workspace.conf'),
        qtConf: join(config, 'qt6ct', 'qt6ct.conf'),
        qtEnv: join(config, 'environment.d', '90-workspace-qt-style.conf'),
        kvantum: join(config, 'Kvantum', 'kvantum.kvconfig'),
        pluginDirs: pluginDirs ?? ['lib', 'lib64', 'lib/x86_64-linux-gnu', 'lib/aarch64-linux-gnu']
            .map((d) => `/usr/${d}/qt6/plugins`),
        themeDirs: themeDirs ?? [join(data, 'themes'), '/usr/local/share/themes', '/usr/share/themes'],
    };
}

const gtk4Import = (paths) => `/* ${MARK} */\n@import url("${GLib.filename_to_uri(paths.adwCss, null)}");\n`;
const qtEnvText = `# ${MARK}\nQT_QPA_PLATFORMTHEME=qt6ct\n`;

function readRecord(paths) {
    try {
        const r = JSON.parse(read(paths.record) ?? '{}');
        return r && typeof r === 'object' && !Array.isArray(r) ? r : {};
    } catch (e) {
        return {};
    }
}

// The folders that `path` still needs.
function missingDirs(path) {
    const dirs = [];
    for (let dir = GLib.path_get_dirname(path); !exists(dir); dir = GLib.path_get_dirname(dir)) dirs.push(dir);
    return dirs;
}

// Writes `text`, making the folder first.
function write(path, text) {
    if (GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755) !== 0)
        throw new Error(`could not create ${GLib.path_get_dirname(path)}`);
    if (read(path) !== text) GLib.file_set_contents(path, text);
}

// Looks once more right before it writes, so an edit that came in since stays.
// The record then still has only texts of ours.
function update(path, text, sums) {
    if (own(path, sums) === null) throw new Error(`${path} changed while the styles were written`);
    write(path, text);
}

// A file that stays behind stops the removal, so the record stays and the next try finds it.
function unlink(path) {
    try {
        Gio.File.new_for_path(path).delete(null);
    } catch (e) {
        // Any other error can hide a file that is still there, such as a closed folder.
        if (!isMissing(e)) throw e;
    }
}

// Removes a file of ours, unless somebody changed it since.
function unwrite(path, text) {
    if (load(path) !== text) return false;
    unlink(path);
    return true;
}

// `about` are the files that come next. The folders they need go into the
// record too, so a stop halfway leaves none behind.
function saveRecord(paths, record, about = []) {
    record.made = [...new Set([...record.made, ...[paths.record, ...about].flatMap(missingDirs)])];
    write(paths.record, JSON.stringify(record));
}

// After one half went: its empty folders go as well, and the record with the last.
function tidyRecord(paths, record) {
    // Deepest first. rmdir refuses a folder that something else uses by now.
    record.made = record.made.sort((a, b) => b.length - a.length)
        .filter((dir) => GLib.rmdir(dir) !== 0 && exists(dir));
    if (record.gtk || record.qt) {
        saveRecord(paths, record);
        return;
    }
    GLib.unlink(paths.record);
    for (const dir of record.made) GLib.rmdir(dir);
}

// What Workspace wrote into qt6ct.conf, and what it was about to write.
const qtConfs = (record) => [record.qt?.conf, record.qt?.before].filter((text) => typeof text === 'string');

// The checksums of the palette that Workspace wrote for qt6ct.
const qtSums = (record) => (record.qt ? record.qt.colors ?? null : undefined);

// The GTK files that Workspace wrote, each with its checksums.
function gtkSums(record) {
    const files = record.gtk?.files ?? {};
    return Array.isArray(files) ? Object.fromEntries(files.map((path) => [path, null])) : files;
}

const oursGtkTheme = (name) => name === 'Workspace' || name === 'Workspace-dark';

/**
 * What the user already has, so it is kept: `gtk4` true, `gtk3` 'settings',
 * 'folder' or 'setting', `qt` 'missing', 'conf', 'env' or 'kvantum'. A falsy
 * value means Workspace may write there. `gtkTheme` is the gtk-theme setting.
 */
export function findConflicts(paths = stylePaths(), { gtkTheme = null, env = GLib.getenv } = {}) {
    const record = readRecord(paths);
    const found = { gtk4: exists(paths.gtk4) && !(read(paths.gtk4) ?? '').includes(gtk4Import(paths)), gtk3: '', qt: '' };

    // The folder first: it stops both halves, the other two only GTK 3.
    if (!record.gtk && Object.values(paths.themes).some(exists)) found.gtk3 = 'folder';
    else if (/^\s*gtk-theme-name\s*=/m.test(read(paths.gtk3Ini) ?? '')) found.gtk3 = 'settings';
    else if (record.gtk?.gtk3 && gtkTheme !== null && !oursGtkTheme(gtkTheme)) found.gtk3 = 'setting';

    const plugin = (kind, name) => paths.pluginDirs.some((d) => exists(join(d, kind, name)));
    const ownPlatform = env('QT_QPA_PLATFORMTHEME');
    const inEnvFiles = () => {
        const dir = join(paths.config, 'environment.d');
        const names = [];
        try {
            const list = Gio.File.new_for_path(dir).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
            for (let info = list.next_file(null); info; info = list.next_file(null)) names.push(info.get_name());
            list.close(null);
        } catch (e) { /* no such folder */ }
        return names.some((n) => n.endsWith('.conf') && join(dir, n) !== paths.qtEnv
            && /^\s*(QT_QPA_PLATFORMTHEME|QT_STYLE_OVERRIDE)\s*=/m.test(read(join(dir, n)) ?? ''));
    };
    // The session sets xdgdesktopportal itself when the user has no theme.
    // qt6ct may be ours from this login, even after the switch went off.
    if ((ownPlatform && !['xdgdesktopportal', 'qt6ct'].includes(ownPlatform)) || env('QT_STYLE_OVERRIDE') || inEnvFiles()) found.qt = 'env';
    else if (plugin('styles', 'libkvantum.so') && exists(paths.kvantum)) found.qt = 'kvantum';
    else if (!plugin('platformthemes', 'libqt6ct.so')) found.qt = 'missing';
    else if (exists(paths.qtConf) && !qtConfs(record).includes(read(paths.qtConf))) found.qt = 'conf';
    else if (exists(paths.qtColors) && !isOurs(read(paths.qtColors), qtSums(record))) found.qt = 'conf';
    else if (exists(paths.qtEnv) && read(paths.qtEnv) !== qtEnvText) found.qt = 'env';
    return found;
}

function gtkFiles(paths, palettes) {
    const files = {
        [paths.adwCss]: libadwaitaCss(palettes.light, palettes.dark),
    };
    for (const scheme of ['light', 'dark']) {
        const name = scheme === 'dark' ? 'adw-gtk3-dark' : 'adw-gtk3';
        const adw = paths.themeDirs.map((d) => join(d, name, 'gtk-3.0', 'gtk.css')).find((f) => read(f) !== null);
        const base = adw ? GLib.filename_to_uri(adw, null)
            : `resource:///org/gtk/libgtk/theme/Adwaita/gtk-contained${scheme === 'dark' ? '-dark' : ''}.css`;
        files[join(paths.themes[scheme], 'gtk-3.0', 'gtk.css')] = gtk3Css(palettes[scheme], base);
        files[join(paths.themes[scheme], 'gtk-4.0', 'gtk.css')] = gtk4ThemeCss(scheme === 'dark');
    }
    return files;
}

function applyGtk(paths, record, palettes, dark, settings) {
    const gtkTheme = settings?.get_string('gtk-theme') ?? null;
    const found = findConflicts(paths, { gtkTheme });
    if (!record.gtk) {
        if (found.gtk3 === 'folder') return; // the folder name is taken, and both halves live in it
        const before = settings?.get_user_value('gtk-theme')?.unpack() ?? null;
        record.gtk = { before, gtk3: false, files: {} };
    }
    const gtk3 = settings !== null && !found.gtk3 && settings.is_writable('gtk-theme');
    if (gtk3) record.gtk.gtk3 = true;
    const had = gtkSums(record);
    const now = {};
    const files = Object.entries(gtkFiles(paths, palettes))
        .filter(([path]) => (now[path] = own(path, had[path])) !== null);
    // The record goes first, with the text that is there and the new one: a stop
    // halfway can then still be undone.
    record.gtk.files = { ...had };
    for (const [path, text] of files) record.gtk.files[path] = sumsOf(now[path], text);
    const gtk4 = !found.gtk4 && !exists(paths.gtk4);
    saveRecord(paths, record, [...files.map(([path]) => path), ...(gtk4 ? [paths.gtk4] : [])]);
    for (const [path, text] of files) update(path, text, record.gtk.files[path]);
    if (gtk4 && !exists(paths.gtk4)) write(paths.gtk4, gtk4Import(paths));
    for (const [path, text] of files) record.gtk.files[path] = [sum(text)];
    saveRecord(paths, record);
    const want = dark ? 'Workspace-dark' : 'Workspace';
    if (gtk3 && gtkTheme !== want) settings.set_string('gtk-theme', want);
}

function removeGtk(paths, record, settings) {
    if (!record.gtk) return;
    // A theme picked after ours is the user's and stays.
    if (record.gtk.gtk3 && settings && oursGtkTheme(settings.get_string('gtk-theme'))) {
        if (record.gtk.before === null) settings.reset('gtk-theme');
        else settings.set_string('gtk-theme', record.gtk.before);
        Gio.Settings.sync();
    }
    const ours = gtk4Import(paths);
    if (!unwrite(paths.gtk4, ours)) {
        // The user added lines of their own: take out only ours.
        const text = read(paths.gtk4);
        if (text?.includes(ours)) {
            // Written in place, so a link of the user's stays a link.
            Gio.File.new_for_path(paths.gtk4).replace_contents(new TextEncoder().encode(text.replace(ours, '')),
                null, false, Gio.FileCreateFlags.NONE, null);
        }
    }
    const own = Object.values(paths.themes).map((d) => `${d}/`);
    for (const [path, sums] of Object.entries(gtkSums(record))) {
        if (own.some((d) => path.startsWith(d)) && !path.includes('/../') && isOurs(load(path), sums)) unlink(path);
    }
    delete record.gtk;
    tidyRecord(paths, record);
}

// "Inter Semi-Bold 11" as { family, size }.
function fontOf(settings, key) {
    const font = Pango.FontDescription.from_string(settings?.get_string(key) ?? '');
    return { family: font.get_family(), size: font.get_size_is_absolute() ? 0 : font.get_size() / Pango.SCALE };
}

function applyQt(paths, record, palette, settings) {
    const { qt } = findConflicts(paths);
    if (qt === 'missing') removeQt(paths, record); // uninstalled since: the login variable would point nowhere
    if (qt) return;
    const conf = qt6ctConf(paths.qtColors, {
        font: fontOf(settings, 'font-name'), fixed: fontOf(settings, 'monospace-font-name'),
        icons: settings?.get_string('icon-theme') ?? '',
    });
    const colors = qtColors(palette);
    const confSums = () => qtConfs(record).map(sum);
    const before = { conf: own(paths.qtConf, confSums()), colors: own(paths.qtColors, qtSums(record)) };
    if (before.conf === null || before.colors === null) return; // changed since findConflicts looked
    // Both texts go in here too, as for GTK.
    record.qt = { conf, before: before.conf, colors: sumsOf(before.colors, colors) };
    saveRecord(paths, record, [paths.qtColors, paths.qtConf, paths.qtEnv]);
    update(paths.qtColors, colors, record.qt.colors);
    update(paths.qtConf, conf, confSums());
    update(paths.qtEnv, qtEnvText, [sum(qtEnvText)]);
    record.qt = { conf, colors: [sum(colors)] };
    saveRecord(paths, record);
}

function removeQt(paths, record) {
    if (!record.qt) return;
    unwrite(paths.qtEnv, qtEnvText);
    for (const text of qtConfs(record)) unwrite(paths.qtConf, text);
    if (isOurs(load(paths.qtColors), qtSums(record))) unlink(paths.qtColors);
    delete record.qt;
    tidyRecord(paths, record);
}

/** True when an earlier run left a style in place, so switching off has work to do. */
export const stylesInPlace = (paths = stylePaths()) => exists(paths.record);

/**
 * Bring the files in line with the switches. `settings` is the
 * org.gnome.desktop.interface Gio.Settings, or null without that schema. Each
 * half stands alone: a failure in one is logged and does not stop the other.
 * Returns false after a failure.
 */
export function syncAppStyles({ gtk, qt, themeCss, dark, accent, settings = null, paths = stylePaths() }) {
    const palettes = {
        light: appPalette({ themeCss, dark: false, accent }),
        dark: appPalette({ themeCss, dark: true, accent }),
    };
    const record = readRecord(paths);
    if (!Array.isArray(record.made)) record.made = [];
    let ok = true;
    for (const [name, run] of [
        ['GTK', () => (gtk ? applyGtk(paths, record, palettes, dark, settings) : removeGtk(paths, record, settings))],
        ['Qt', () => (qt ? applyQt(paths, record, palettes[dark ? 'dark' : 'light'], settings) : removeQt(paths, record))],
    ]) {
        try {
            run();
        } catch (e) {
            ok = false;
            logError(e, `the styles for ${name} apps could not be ${(name === 'GTK' ? gtk : qt) ? 'written' : 'removed'}`);
        }
    }
    return ok;
}

/** The gtk-theme an app in a sandbox should hear about: the user's, never ours, whose files it cannot see. */
export function sandboxGtkTheme(current, paths = stylePaths()) {
    if (!oursGtkTheme(current)) return current;
    const before = readRecord(paths).gtk?.before;
    return typeof before === 'string' ? before : null;
}
