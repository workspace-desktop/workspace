// Adds files to the desktop's list of recently used files, which file pickers, the Dash and the
// app menu show. GTK's own Gtk.RecentManager does this too, but the portal runs without GTK, and
// GTK writes only after a moment, when a program may be gone already.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

// Entries that stay on the list, as in GTK.
const MOST = 1000;
// Files of one call, so that a choice of hundreds doesn't push out all others.
const OF_ONE_CALL = 100;
// Another program can write the list between our reading and writing. Then we start again.
const TRIES = 5;

/**
 * From when on files count as recent, as the person chose under Privacy in Settings. In seconds
 * since 1970: 0 if they always do, Infinity if there is to be no list.
 */
function since() {
    const schema = Gio.SettingsSchemaSource.get_default()?.lookup('org.gnome.desktop.privacy', true);
    if (!schema?.has_key('remember-recent-files') || !schema.has_key('recent-files-max-age')) return 0;
    const settings = new Gio.Settings({ settings_schema: schema });
    const days = settings.get_int('recent-files-max-age');
    if (!settings.get_boolean('remember-recent-files') || days === 0) return Infinity;
    // A number of days that reaches back before 1970 means always too.
    return days < 0 ? 0 : Math.max(0, Math.floor(Date.now() / 1000) - days * 86_400);
}

/** The same as a text that sorts with the times in the list: '' for always, and one after all others for never. */
export function recentSince() {
    const start = since();
    if (start === 0) return '';
    return start === Infinity ? '9999' : new Date(start * 1000).toISOString();
}

/** The content of `file` and its mark, which changes with the content. Nulls if there is no file. */
function read(file) {
    return new Promise((resolve, reject) => file.load_contents_async(null, (_f, res) => {
        try {
            const [, bytes, mark] = file.load_contents_finish(res);
            resolve([bytes, mark]);
        } catch (e) {
            if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)) resolve([null, null]);
            else reject(e);
        }
    }));
}

/** Make an empty `file`, so that it has a mark. Another program may have been faster. */
function create(file) {
    return new Promise((resolve, reject) => file.create_async(
        Gio.FileCreateFlags.PRIVATE, GLib.PRIORITY_DEFAULT, null, (_f, res) => {
            try {
                file.create_finish(res).close(null);
                resolve();
            } catch (e) {
                if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.EXISTS)) resolve();
                else reject(e);
            }
        }));
}

/**
 * Resolves to false if the file no longer has this mark. GIO looks at the mark just before it
 * writes. A program that writes in the same few milliseconds can still take away one entry.
 */
function write(file, bytes, mark) {
    return new Promise((resolve, reject) => file.replace_contents_bytes_async(
        new GLib.Bytes(bytes), mark, false, Gio.FileCreateFlags.PRIVATE, null, (_f, res) => {
            try {
                file.replace_contents_finish(res);
                resolve(true);
            } catch (e) {
                if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.WRONG_ETAG)) resolve(false);
                else reject(e);
            }
        }));
}

/**
 * The list in `bytes` with `uris` as its newest entries, and without those from before `start`.
 * Throws if `bytes` is no such list.
 */
function withFiles(bytes, uris, app, start) {
    const list = new GLib.BookmarkFile();
    if (bytes.length) list.load_from_data(bytes);
    for (const uri of uris) {
        if (!list.has_item(uri)) {
            // GTK leaves out entries without a type.
            const [type] = Gio.content_type_guess(uri, null);
            list.set_mime_type(uri, Gio.content_type_get_mime_type(type) ?? 'application/octet-stream');
        }
        // This also sets the time of an entry that is there already.
        list.add_application(uri, app, 'gio open %u');
    }
    const all = list.get_uris().map((uri) => [uri, list.get_modified_date_time(uri).to_unix()]);
    all.sort((a, b) => b[1] - a[1]);
    all.forEach(([uri, time], n) => {
        if (n >= MOST || time < start) list.remove_item(uri);
    });
    return list.to_data();
}

let last = Promise.resolve();
/**
 * Add the files `uris`, which the program `app` opened or saved. Resolves when they are on the
 * list, or when that did not work, which is only logged.
 */
export function rememberFiles(uris, app) {
    last = last.then(async () => {
        const start = since();
        if (!uris.length || start === Infinity) return;
        const folder = GLib.get_user_data_dir();
        GLib.mkdir_with_parents(folder, 0o700);
        const file = Gio.File.new_for_path(`${folder}/recently-used.xbel`);
        for (let n = 0; n < TRIES; n++) {
            const [bytes, mark] = await read(file);
            if (mark === null) await create(file);
            else if (await write(file, withFiles(bytes, uris.slice(0, OF_ONE_CALL), app, start), mark)) return;
        }
        throw new Error('other programs keep writing it');
    }).catch((e) => logError(e, 'the list of recently used files stays as it is'));
    return last;
}
