// "Show in files" of apps: org.freedesktop.FileManager1. Workspace owns the name from the login
// on, so a click opens the file manager that the person chose, whichever others are installed.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { execArgv } from '../workspace-launcher/exec-line.js';

export const NAME = 'org.freedesktop.FileManager1';
const PATH = '/org/freedesktop/FileManager1';
const FOLDER = 'inode/directory';
const manager = Gio.DBusNodeInfo.new_for_xml(`<node><interface name="${NAME}">
  <method name="ShowFolders"><arg type="as"/><arg type="s"/></method>
  <method name="ShowItems"><arg type="as"/><arg type="s"/></method>
  <method name="ShowItemProperties"><arg type="as"/><arg type="s"/></method></interface></node>`).interfaces[0];

// Files in one call, and folders that open for it.
const FILES = 200;
const FOLDERS = 10;
const LONGEST = 8192;
// Calls within this time. Each can start a program, and an app can call as often as it likes.
const CALLS = 5;
const CALLS_MS = 10000;
// How far up to look for a folder that is there.
const LEVELS = 40;
// A program that has not started by then is not coming.
const PATIENCE_MS = 10000;
// A program that the bus has just started has its name before it takes calls. Nemo needs half a
// second for that.
const STARTING_TRIES = 10;
const STARTING_MS = 200;

// How a program shows files in their folder. `bus` offers the same object under the program's own
// name. `flag` goes before the files on its command line. Every other program gets the folder.
// Caja has `--select`, but only passes the files on to `NAME`, which is us.
const SELECT = {
    'org.gnome.nautilus': { bus: 'org.gnome.Nautilus' },
    nemo: { bus: 'org.Nemo' },
    thunar: { bus: 'org.xfce.Thunar' },
    'thunar-file-manager': { bus: 'org.xfce.Thunar' },
    filespace: { flag: '--select' },
    'org.kde.dolphin': { flag: '--select' },
    caja: {},
    'caja-folder-handler': {},
};

/**
 * `uri` as an address of a file of this computer, or null. Every other scheme is refused: an app
 * without network could reach it through the file manager.
 */
function fileAddress(uri) {
    if (typeof uri !== 'string' || uri.length > LONGEST || !/^file:\/\/(localhost)?\/\S*$/.test(uri)) return null;
    const address = uri.replace(/^file:\/\/localhost/, 'file://').replace(/[?#].*$/, '');
    return Gio.File.new_for_uri(address).is_native() ? address : null;
}

/** The folder that holds `uri`. The address says it, no drive is asked. */
function above(uri) {
    const path = uri.slice('file://'.length).replace(/\/+$/, '');
    return `file://${path.replace(/[^/]*$/, '') || '/'}`;
}

const isFolder = (uri, cancellable) => new Promise((resolve) => {
    Gio.File.new_for_uri(uri).query_info_async('standard::type', Gio.FileQueryInfoFlags.NONE,
        GLib.PRIORITY_DEFAULT, cancellable, (file, res) => {
            try {
                resolve(file.query_info_finish(res).get_file_type() === Gio.FileType.DIRECTORY);
            } catch (e) {
                resolve(false); // gone, or not for this person
            }
        });
});

/**
 * `uri` if it is a folder, or else the first one above it. Some file managers open or run
 * a file that they are given as a folder. Null if there is none, or if the drive does not answer.
 */
async function folderAt(uri) {
    const cancellable = new Gio.Cancellable();
    let timer = 0;
    const late = new Promise((resolve) => {
        timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, PATIENCE_MS, () => {
            timer = 0;
            cancellable.cancel();
            log('workspace-portal: a drive did not answer, so its folder was not shown');
            resolve(null);
            return GLib.SOURCE_REMOVE;
        });
    });
    const look = async () => {
        let at = uri;
        for (let n = 0; n < LEVELS && !cancellable.is_cancelled(); n++) {
            if (await isFolder(at, cancellable)) return at;
            at = above(at);
        }
        return null;
    };
    try {
        return await Promise.race([look(), late]);
    } finally {
        if (timer) GLib.source_remove(timer);
    }
}

/** Each folder of `uris` once, and only what is a folder. */
async function onlyFolders(uris) {
    const found = await Promise.all([...new Set(uris)].slice(0, FOLDERS).map(folderAt));
    return [...new Set(found.filter((uri) => uri !== null))];
}

/** How `id`, a desktop file, shows files: `{ bus }`, `{ flag }`, `{}` for only the folder, or null if it is not known. */
const selectorFor = (id) => SELECT[(id ?? '').replace(/\.desktop$/, '').toLowerCase()] ?? null;

/**
 * The command line of `app` without files, or null if it takes no option of ours: the command of
 * an app from Flatpak is `flatpak`, which would take the option for itself.
 */
function commandOf(app) {
    try {
        const argv = execArgv(app.get_commandline(), { name: app.get_name() });
        return GLib.path_get_basename(argv[0]) === 'flatpak' ? null : argv;
    } catch (e) {
        logError(e, `workspace-portal: the command of ${app.get_id()}`);
        return null;
    }
}

/** Whether a program is on the bus, but not what was called. */
const notThere = (e) => [Gio.DBusError.UNKNOWN_METHOD, Gio.DBusError.UNKNOWN_OBJECT].some((code) => e.matches(Gio.DBusError, code));

// What the person chose for folders. GIO does not tell it from a guess of its own.
function chosen() {
    try {
        const file = new GLib.KeyFile();
        file.load_from_file(GLib.build_filenamev([GLib.get_user_config_dir(), 'mimeapps.list']), GLib.KeyFileFlags.NONE);
        return file.get_string_list('Default Applications', FOLDER);
    } catch (e) {
        return []; // no such file, or nothing in it for folders
    }
}

/**
 * The program that opens folders, or null. Music players and code editors open folders too, so
 * one that the person did not choose has to be a file manager.
 */
export function folderProgram(usual, all, own) {
    const manages = (app) => (app.get_categories() ?? '').split(';').includes('FileManager') || selectorFor(app.get_id());
    if (usual && (own.includes(usual.get_id()) || manages(usual))) return usual;
    return all.find(manages) ?? null;
}

/**
 * Answer calls on `bus`. `launch(app, uris, token)` and `run(argv, app, token)` start programs
 * outside of the portal. On a system without a file manager, `view(uri, inside)` shows the folder
 * `uri`, or with `inside` the one that `uri` is in. `now()` is a time in milliseconds.
 */
export function exportFileManager(bus, { launch, run, view, defaultApp = null, now = () => GLib.get_monotonic_time() / 1000 }) {
    const usual = defaultApp ?? (() => folderProgram(Gio.AppInfo.get_default_for_type(FOLDER, false), Gio.AppInfo.get_all_for_type(FOLDER), chosen()));

    async function show(method, uris, token) {
        const app = usual();
        const inside = method !== 'ShowFolders';
        if (!app) {
            const uri = inside ? uris[0] : (await onlyFolders(uris.slice(0, 1)))[0];
            if (uri) view(uri, inside);
            return;
        }
        const folders = async () => {
            const there = await onlyFolders(inside ? uris.map(above) : uris);
            if (there.length) launch(app, there, token);
        };
        const selector = selectorFor(app.get_id());
        const command = inside && selector?.flag ? commandOf(app) : null;
        if (command) {
            run([...command, selector.flag, ...uris], app, token);
        } else if (selector?.bus) {
            const files = inside ? uris : await onlyFolders(uris);
            if (files.length === 0) return;
            const ask = (tries) => bus.call(selector.bus, PATH, NAME, method, new GLib.Variant('(ass)', [files, token]), null,
                Gio.DBusCallFlags.NONE, PATIENCE_MS, null, (_bus, res) => {
                    try {
                        bus.call_finish(res);
                    } catch (e) {
                        if (tries > 1 && notThere(e)) {
                            GLib.timeout_add(GLib.PRIORITY_DEFAULT, STARTING_MS, () => {
                                ask(tries - 1);
                                return GLib.SOURCE_REMOVE;
                            });
                            return;
                        }
                        // At least the folder.
                        logError(e, `workspace-portal: ${selector.bus} did not show the files`);
                        folders().catch(wrong);
                    }
                });
            ask(STARTING_TRIES);
        } else {
            await folders();
        }
    }
    const wrong = (e) => logError(e, 'workspace-portal: the files could not be shown');

    // When the last calls came. An app gets a new name on the bus with every connection, so this
    // counts those of all.
    let calls = [];

    return bus.register_object(PATH, manager, (_c, _sender, _path, _iface, method, params, invocation) => {
        const [uris, token] = params.deep_unpack();
        const good = uris.slice(0, FILES).map(fileAddress).filter((uri) => uri !== null);
        if (good.length === 0) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs', 'No address of a file');
            return;
        }
        const time = now();
        calls = calls.filter((then) => time - then < CALLS_MS);
        if (calls.length >= CALLS) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.LimitsExceeded', 'Too many calls, try again in some seconds');
            return;
        }
        calls.push(time);
        invocation.return_value(null);
        show(method, good, token.length <= 256 ? token : '').catch(wrong);
    }, null, null);
}
