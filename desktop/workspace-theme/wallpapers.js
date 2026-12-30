// The pictures a desktop shows while nobody picked one: those in the two folders under
// Pictures, or else the wallpapers that come in a package of their own.
//
// Such a package is a folder with pictures and a wallpapers.json (docs/wallpapers.md). A
// distribution can bring its own, or none. The lock screen reads the same files, see
// workspace-core/src/bin/workspace-lock/packs.rs.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const IMAGE_EXTS = ['.jpg', '.jpeg', '.png', '.webp', '.bmp', '.gif', '.svg'];
const PACK_ROOTS = [
    GLib.build_filenamev([GLib.get_user_data_dir(), 'workspace', 'wallpapers']),
    '/usr/local/share/workspace/wallpapers',
    '/usr/share/workspace/wallpapers',
];
const MAX_PACKS = 32;
const MAX_PICTURES = 200;
const MAX_BYTES = 256 * 1024;

const isObject = (v) => typeof v === 'object' && v !== null && !Array.isArray(v);

// The names in a folder that have the type, sorted. Empty for a folder that is not there.
function names(dir, type) {
    const out = [];
    try {
        const en = Gio.File.new_for_path(dir).enumerate_children(
            'standard::name,standard::type', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = en.next_file(null)) !== null) {
            // Only regular files are pictures (a FIFO named *.jpg would block the main loop
            // forever in a synchronous decode). Links count as what they lead to.
            if (info.get_file_type() !== type) continue;
            try {
                out.push(info.get_name());
            } catch (e) {
                // a name that is not UTF-8: no config could hold it
            }
        }
        en.close(null);
    } catch (e) {
        // missing or unreadable: nothing in it
    }
    return out.sort();
}

/** Sorted paths of the image files in a folder. Empty when it cannot be read. */
export function listImages(dir) {
    return names(dir, Gio.FileType.REGULAR)
        .filter((name) => IMAGE_EXTS.some((e) => name.toLowerCase().endsWith(e)))
        .map((name) => GLib.build_filenamev([dir, name]));
}

/** The folder a mode draws from while the config names none: Pictures/wallpaper or Pictures/wallpaper-dark. */
export function defaultFolder(theme) {
    const pictures = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_PICTURES)
        || GLib.build_filenamev([GLib.get_home_dir(), 'Pictures']);
    return GLib.build_filenamev([pictures, theme === 'dark' ? 'wallpaper-dark' : 'wallpaper']);
}

// Nothing for a file that is not there, is no plain file, or is not UTF-8.
function readText(path) {
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'standard::type,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > MAX_BYTES) return '';
        return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(GLib.file_get_contents(path)[1]);
    } catch (e) {
        return '';
    }
}

const text = (v) => (typeof v === 'string' && v.trim() && v.length <= 200 ? v.trim() : null);

function readPack(dir) {
    let doc;
    try {
        doc = JSON.parse(readText(GLib.build_filenamev([dir, 'wallpapers.json'])));
    } catch (e) {
        return null;
    }
    if (!isObject(doc) || doc.version !== 1) return null;
    // A name in this folder, never a path out of it.
    const picture = (name) => {
        if (typeof name !== 'string' || !/^[^./\0][^/\0]*$/.test(name)) return null;
        const path = GLib.build_filenamev([dir, name]);
        return GLib.file_test(path, GLib.FileTest.IS_REGULAR) ? path : null;
    };
    const light = picture(doc.light);
    const dark = picture(doc.dark);
    return {
        priority: Number.isFinite(doc.priority) ? doc.priority : 0,
        light: light ?? dark,
        dark: dark ?? light,
        pictures: (Array.isArray(doc.wallpapers) ? doc.wallpapers : []).slice(0, MAX_PICTURES).filter(isObject)
            .map((w) => ({
                path: picture(w.file),
                title: text(w.title) ?? w.file,
                by: text(w.by),
                license: text(w.license),
                url: text(w.url)?.match(/^https:\/\/\S+$/)?.[0] ?? null,
                color: text(w.color)?.match(/^#[0-9a-f]{6}$/i)?.[0].toLowerCase() ?? null,
            }))
            .filter((w) => w.path),
    };
}

/** The installed packages of wallpapers. The one with the highest `priority` comes first, the user's own before the system's. */
export function wallpaperPacks(roots = PACK_ROOTS) {
    return roots
        .flatMap((root) => names(root, Gio.FileType.DIRECTORY).slice(0, MAX_PACKS)
            .map((name) => readPack(GLib.build_filenamev([root, name]))))
        .filter(Boolean)
        .sort((a, b) => b.priority - a.priority);
}

// The pictures a package gives light and dark mode, or null without such a package.
function packDefault(packs) {
    const pack = packs.find((p) => p.light);
    return pack ? { light: pack.light, dark: pack.dark } : null;
}

/** What to call the pictures from packages, by path: "Leaves by cadenwolfgang". */
export const packLabels = (packs) => new Map(packs.flatMap((p) => p.pictures.map(
    ({ path, title, by }) => [path, by ? `${title} by ${by}` : title])));

/** The user's theme. */
export const THEME_CSS = GLib.getenv('WORKSPACE_THEME')
    || GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'theme.css']);

/** Whether a theme paints the desktop itself. No package puts a picture over that. */
export const themePaintsDesktop = (css = readText(THEME_CSS)) => /\.wp-(dark|light|none)(?![\w-])/
    .test(css.replace(/\/\*[^]*?(\*\/|$)/g, ''));

/** What the desktop shows without a picture: the accent color, darker towards the bottom. */
export const PLAIN_CSS = '.wp-none { background-image: linear-gradient(to bottom, @workspace_accent, mix(@workspace_accent, black, 0.6)); }';

// Whether an entry of the wallpaper config names a file.
const named = (v) => (isObject(v) ? Object.values(v).some(named) : typeof v === 'string' && v !== '');
const defaultFolders = () => ['light', 'dark'].map(defaultFolder);

/**
 * What both modes show while the wallpaper config `wp` names no picture, as { light, dark }.
 * Null when it names one, when a folder of the user has some, or when the theme paints
 * the desktop.
 */
export function unpickedPictures(wp, packs = wallpaperPacks(), painted = themePaintsDesktop(),
    folders = defaultFolders()) {
    const w = isObject(wp) ? wp : {};
    if (['image', 'folder'].includes(w.source) || named(w.default) || named(w.outputs)
        || named({ light: w.folder?.light, dark: w.folder?.dark })) return null;
    if (painted || folders.some((folder) => listImages(folder).length > 0)) return null;
    return packDefault(packs);
}

/** Whether a screen without a picture of its own shows none, as workspace-wallpaper decides it. */
export function showsPlain(wp, packs = wallpaperPacks(), painted = themePaintsDesktop(), folders = defaultFolders()) {
    const w = isObject(wp) ? wp : {};
    if (w.source === 'image') return !named(w.default);
    if (w.source === 'folder' || named(w.default)) return false;
    if (named(w.outputs)) return true;
    return !named({ light: w.folder?.light, dark: w.folder?.dark })
        && folders.every((folder) => listImages(folder).length === 0) && (painted || !packDefault(packs));
}
