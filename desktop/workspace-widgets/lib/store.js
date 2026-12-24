// Where widgets live on disk. No GTK. The host, Settings and the command share it.
//
//   $XDG_DATA_HOME/workspace/widgets/<id>/            the widget: widget.json, widget.js, pictures
//   $XDG_DATA_HOME/workspace/widget-data/<id>.json    what the widget saved itself
//   $XDG_CONFIG_HOME/workspace/widgets/desktop/<id>.json    on the desktop: screen, place and size
//   $XDG_CONFIG_HOME/workspace/widgets/settings/<id>.json   what the user filled in
//   $XDG_STATE_HOME/workspace/widgets/<id>/           the user's yes, the last content, the log
//
// One file per widget: no two programs ever write the same file for different
// widgets, and the host runs exactly while the desktop folder has an entry.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { ID, permissionKey, readManifest, settingValues, storedSettings } from './manifest.js';
import { oneLine } from './text.js';
import { checkTree } from './tree.js';

const dir = (...parts) => GLib.build_filenamev(parts);
const HERE = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
export const KIT_DIR = GLib.canonicalize_filename(dir(HERE, '..'), null);
export const EXAMPLES_DIR = dir(KIT_DIR, 'examples');
export const WIDGETS_DIR = dir(GLib.get_user_data_dir(), 'workspace', 'widgets');
export const DATA_DIR = dir(GLib.get_user_data_dir(), 'workspace', 'widget-data');
const CONFIG = dir(GLib.get_user_config_dir(), 'workspace', 'widgets');
export const DESKTOP_DIR = dir(CONFIG, 'desktop');
/** The places while Widgets is off in Settings > Labs. */
const HIDDEN_DIR = dir(CONFIG, 'desktop-off');
export const SETTINGS_DIR = dir(CONFIG, 'settings');
export const STATE_DIR = dir(GLib.get_user_state_dir(), 'workspace', 'widgets');
export const CACHE_DIR = dir(GLib.get_user_cache_dir(), 'workspace', 'widgets');
export const STATE_BYTES = 65536;
const LOG_BYTES = 65536;

/**
 * The bytes of a regular file of at most `max` bytes, or null. It never reads
 * more than `max` + 1 bytes, also when the file grows after it was measured.
 */
export function readBytes(path, max = 1048576) {
    try {
        const file = Gio.File.new_for_path(path);
        const info = file.query_info('standard::type,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > max) return null;
        const stream = file.read(null);
        try {
            const parts = [];
            let got = 0;
            for (;;) {
                const part = stream.read_bytes(Math.min(1048576, max + 1 - got), null).toArray();
                if (part.length === 0) break;
                got += part.length;
                if (got > max) return null;
                parts.push(part);
            }
            const out = new Uint8Array(got);
            parts.reduce((at, part) => { out.set(part, at); return at + part.length; }, 0);
            return out;
        } finally {
            stream.close(null);
        }
    } catch (e) {
        return null;
    }
}

export function readText(path, max = 1048576) {
    const bytes = readBytes(path, max);
    return bytes && new TextDecoder().decode(bytes);
}

const COPY_BYTES = 32 * 1048576;

export function readJson(path) {
    try {
        const v = JSON.parse(readText(path) ?? 'null');
        return v && typeof v === 'object' ? v : null;
    } catch (e) {
        return null;
    }
}

function write(path, text, mode = 0o600) {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o700);
    GLib.file_set_contents_full(path, new TextEncoder().encode(text), GLib.FileSetContentsFlags.CONSISTENT, mode);
}
const writeJson = (path, v) => write(path, `${JSON.stringify(v, null, 2)}\n`);

function remove(path) {
    try {
        Gio.File.new_for_path(path).delete(null);
    } catch (e) {
        if (!e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)) throw e;
    }
}

function names(path, suffix = '') {
    const out = [];
    try {
        const list = Gio.File.new_for_path(path).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        for (let i = list.next_file(null); i; i = list.next_file(null)) {
            const n = i.get_name();
            if (n.endsWith(suffix) && ID.test(n.slice(0, n.length - suffix.length))) out.push(n.slice(0, n.length - suffix.length));
        }
        list.close(null);
    } catch (e) { /* no folder yet */ }
    return out.sort();
}

/**
 * The widget in the folder `path`: `{ id, dir, builtin, manifest, problems }`.
 * `manifest` is null while something is wrong. Null when there is no such folder.
 */
export function widgetAt(path, id = GLib.path_get_basename(path), builtin = false) {
    let info;
    try {
        info = Gio.File.new_for_path(path).query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
    } catch (e) {
        return null;
    }
    const wrong = (message) => ({ id, dir: path, builtin, manifest: null, problems: [{ line: 1, message }] });
    // The sandbox shows this folder to the code, so a link to another place would show that place.
    if (info.get_file_type() !== Gio.FileType.DIRECTORY) return wrong('The widget must be a real folder, not a link');
    const text = readText(dir(path, 'widget.json'), 65536);
    if (text === null) return wrong('widget.json is missing or larger than 64 KB');
    const widget = { id, dir: path, builtin, ...readManifest(text) };
    if (!GLib.file_test(dir(path, 'widget.js'), GLib.FileTest.IS_REGULAR)) return wrong('widget.js is missing');
    return widget;
}

/** The widget called `id`. The user's own folder goes before the one that ships. */
export function findWidget(id) {
    if (typeof id !== 'string' || !ID.test(id)) return null;
    return widgetAt(dir(WIDGETS_DIR, id), id) ?? widgetAt(dir(EXAMPLES_DIR, id), id, true);
}

/** Every widget there is, by name. */
export function allWidgets() {
    return [...new Set([...names(WIDGETS_DIR), ...names(EXAMPLES_DIR)])].map(findWidget).filter(Boolean)
        .sort((a, b) => (a.manifest?.name ?? a.id).localeCompare(b.manifest?.name ?? b.id));
}

// --- on the desktop ------------------------------------------------------------

const placePath = (id) => dir(DESKTOP_DIR, `${id}.json`);
/** { output, column, row, columns, rows } as far as they are known, or null when it is not there. */
export const readPlace = (id) => (GLib.file_test(placePath(id), GLib.FileTest.EXISTS) ? readJson(placePath(id)) ?? {} : null);
export const writePlace = (id, place) => writeJson(placePath(id), place);
export const removePlace = (id) => remove(placePath(id));
export const placedIds = () => names(DESKTOP_DIR, '.json');
function movePlaces(from, to) {
    const ids = names(from, '.json');
    if (ids.length) GLib.mkdir_with_parents(to, 0o700);
    for (const id of ids) {
        Gio.File.new_for_path(dir(from, `${id}.json`)).move(Gio.File.new_for_path(dir(to, `${id}.json`)),
            Gio.FileCopyFlags.OVERWRITE, null, null);
    }
}
/** Take every widget off the desktop, and put them back where they were. */
export const hideWidgets = () => movePlaces(DESKTOP_DIR, HIDDEN_DIR);
export const showWidgets = () => movePlaces(HIDDEN_DIR, DESKTOP_DIR);
/** Is the folder empty? Any file in it starts the host, so the host stays until then. */
export function desktopEmpty() {
    try {
        return GLib.Dir.open(DESKTOP_DIR, 0).read_name() === null;
    } catch (e) {
        return true;
    }
}

// --- settings ------------------------------------------------------------------

const settingsPath = (id) => dir(SETTINGS_DIR, `${id}.json`);
export const readSettings = (widget) => settingValues(widget.manifest, readJson(settingsPath(widget.id)));
export function writeSetting(widget, key, value) {
    writeJson(settingsPath(widget.id), storedSettings(widget.manifest, { ...readSettings(widget), [key]: value }));
}

/** Write the settings again as they are, so that the host refreshes the widget. */
export const touchSettings = (widget) => writeJson(settingsPath(widget.id), storedSettings(widget.manifest, readSettings(widget)));

/** Copy a widget into the user's folder under a new id. Its settings and content stay behind. */
export function copyWidget(widget, id) {
    const to = dir(WIDGETS_DIR, id);
    let left = 200;
    let bytes = COPY_BYTES;
    const copy = (from, target) => {
        GLib.mkdir_with_parents(target, 0o755);
        const list = Gio.File.new_for_path(from).enumerate_children('standard::name,standard::type,standard::size', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        for (let i = list.next_file(null); i; i = list.next_file(null)) {
            const [a, b] = [dir(from, i.get_name()), dir(target, i.get_name())];
            if (--left < 0) throw new Error('This widget has too many files to copy');
            if (i.get_file_type() === Gio.FileType.DIRECTORY) copy(a, b);
            // The shipped files may be read only. The copy is there to be changed.
            else if (i.get_file_type() === Gio.FileType.REGULAR) {
                const data = readBytes(a, bytes);
                if (data === null) throw new Error('This widget is too large to copy');
                bytes -= data.length;
                GLib.file_set_contents(b, data);
            }
        }
        list.close(null);
    };
    copy(widget.dir, to);
    const path = dir(to, 'widget.json');
    const name = `${widget.manifest?.name ?? id} 2`.slice(0, 40);
    GLib.file_set_contents(path, readText(path).replace(/("name"\s*:\s*)"(?:[^"\\]|\\.)*"/, (_m, key) => `${key}${JSON.stringify(name)}`));
}

// --- the user's yes ------------------------------------------------------------

const statePath = (id, name) => dir(STATE_DIR, id, name);
/** Did the user allow exactly what this widget asks for now? */
export const isAllowed = (widget) => readJson(statePath(widget.id, 'allowed.json'))?.permissions === permissionKey(widget.manifest);
/** Did the user allow an earlier version, which asked for something else? */
export const wasAllowed = (widget) => readJson(statePath(widget.id, 'allowed.json')) !== null;
export const allow = (widget) => writeJson(statePath(widget.id, 'allowed.json'), { permissions: permissionKey(widget.manifest), at: new Date().toISOString() });
export const disallow = (id) => remove(statePath(id, 'allowed.json'));

// --- what it saved and showed ------------------------------------------------------

export const readState = (id) => readJson(dir(DATA_DIR, `${id}.json`)) ?? {};
/** Keep the widget's state. Returns false when it is too large. */
export function writeState(id, state) {
    const text = JSON.stringify(state ?? {});
    if (text.length > STATE_BYTES) return false;
    const path = dir(DATA_DIR, `${id}.json`);
    if (readText(path) !== text) write(path, text);
    return true;
}
/**
 * The last content: { tree, size, at, next, version, error }, or null. `at` and `next` are in
 * milliseconds. A damaged part counts as missing: a timer or a clock made from a
 * damaged time would never rest, and an exception here would end the host at each start.
 */
export function readLast(id) {
    const last = readJson(statePath(id, 'last.json'));
    if (!last) return null;
    const time = (v) => (Number.isFinite(v) ? v : undefined);
    return {
        tree: last.tree ? checkTree(last.tree).tree : null,
        size: Array.isArray(last.size) && last.size.every(Number.isInteger) ? last.size : undefined,
        at: time(last.at) ?? 0,
        next: time(last.next),
        version: last.version,
        error: typeof last.error?.message === 'string' ? last.error : null,
    };
}
export const writeLast = (id, last) => write(statePath(id, 'last.json'), JSON.stringify(last));

/** Add lines to the widget's log. It keeps the newest 64 KB. */
export function addToLog(id, lines) {
    if (lines.length === 0) return;
    const path = statePath(id, 'log.txt');
    const now = GLib.DateTime.new_now_local().format('%Y-%m-%d %H:%M:%S');
    const text = `${readText(path) ?? ''}${lines.map((l) => `${now}  ${oneLine(l).trimEnd()}\n`).join('')}`;
    const tail = text.slice(-LOG_BYTES);
    write(path, tail.length < text.length ? tail.slice(tail.indexOf('\n') + 1) : tail);
}
export const readLog = (id) => readText(statePath(id, 'log.txt')) ?? '';

/** Forget everything about a widget that is gone. Its own folder stays. */
export function forget(id) {
    if (typeof id !== 'string' || !ID.test(id)) throw new Error(`"${id}" is not the name of a widget`);
    for (const p of [placePath(id), dir(HIDDEN_DIR, `${id}.json`), settingsPath(id), dir(DATA_DIR, `${id}.json`), ...['allowed.json', 'last.json', 'log.txt'].map((n) => statePath(id, n))]) remove(p);
    // Its state folder, once empty. A file Workspace did not make there stays.
    try {
        remove(dir(STATE_DIR, id));
    } catch (e) {
        if (!e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_EMPTY)) throw e;
    }
    // The pictures it loaded from the web. The folder holds plain files only.
    const cache = dir(CACHE_DIR, id);
    try {
        const list = Gio.File.new_for_path(cache).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        for (let i = list.next_file(null); i; i = list.next_file(null)) remove(dir(cache, i.get_name()));
    } catch (e) {
        if (!e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)) throw e;
    }
    remove(cache);
}
