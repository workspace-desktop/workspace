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

/** Whether the person lets the desktop keep this list (Settings, Privacy). */
function isKept() {
    const schema = Gio.SettingsSchemaSource.get_default()?.lookup('org.gnome.desktop.privacy', true);
    if (!schema?.has_key('remember-recent-files') || !schema.has_key('recent-files-max-age')) return true;
    const settings = new Gio.Settings({ settings_schema: schema });
    return settings.get_boolean('remember-recent-files') && settings.get_int('recent-files-max-age') !== 0;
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

/** Resolves to false if the file no longer has this mark. */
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

/** The list in `bytes` with `uris` as its newest entries. Throws if `bytes` is no such list. */
function withFiles(bytes, uris, app) {
    const list = new GLib.BookmarkFile();
    if (bytes?.length) list.load_from_data(bytes);
    for (const uri of uris) {
        if (!list.has_item(uri)) {
            // GTK leaves out entries without a type.
            const [type] = Gio.content_type_guess(uri, null);
            list.set_mime_type(uri, Gio.content_type_get_mime_type(type) ?? 'application/octet-stream');
        }
        // This also sets the time of an entry that is there already.
        list.add_application(uri, app, 'gio open %u');
    }
    const all = list.get_uris();
    if (all.length > MOST) {
        const age = new Map(all.map((uri) => [uri, list.get_modified_date_time(uri).to_unix()]));
        all.sort((a, b) => age.get(a) - age.get(b));
        for (const uri of all.slice(0, all.length - MOST)) list.remove_item(uri);
    }
    return list.to_data();
}

let last = Promise.resolve();
/**
 * Add the files `uris`, which the program `app` opened or saved. Resolves when they are on the
 * list, or when that did not work, which is only logged.
 */
export function rememberFiles(uris, app) {
    last = last.then(async () => {
        if (!uris.length || !isKept()) return;
        const folder = GLib.get_user_data_dir();
        GLib.mkdir_with_parents(folder, 0o700);
        const file = Gio.File.new_for_path(`${folder}/recently-used.xbel`);
        for (let n = 0; n < TRIES; n++) {
            const [bytes, mark] = await read(file);
            if (await write(file, withFiles(bytes, uris.slice(0, OF_ONE_CALL), app), mark)) return;
        }
        throw new Error('other programs keep writing it');
    }).catch((e) => logError(e, 'the list of recently used files stays as it is'));
    return last;
}
