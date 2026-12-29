// "Show in files" of apps: org.freedesktop.FileManager1. Workspace owns the name from the login
// on, so a click opens the file manager that the person chose, whichever others are installed.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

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
// A program that has not started by then is not coming.
const PATIENCE_MS = 10000;

// How a program shows files in their folder. `bus` offers the same object under the program's own
// name. `flag` goes before the files on its command line. Every other program gets the folder.
const SELECT = {
    'org.gnome.nautilus': { bus: 'org.gnome.Nautilus' },
    nemo: { bus: 'org.Nemo' },
    thunar: { bus: 'org.xfce.Thunar' },
    'thunar-file-manager': { bus: 'org.xfce.Thunar' },
    'org.kde.dolphin': { flag: '--select' },
    caja: { flag: '--select' },
    'caja-folder-handler': { flag: '--select' },
};

export const isAddress = (uri) => typeof uri === 'string' && uri.length <= LONGEST && /^[a-z][a-z0-9+.-]*:\/\S*$/i.test(uri);

/** The folders that hold `uris`, each once. The address says it, no drive is asked. */
export function foldersOf(uris) {
    const above = (uri) => uri.replace(/[?#].*$/, '').replace(/\/+$/, '').replace(/\/[^/]*$/, '/');
    return [...new Set(uris.map(above))].slice(0, FOLDERS);
}

/** How `id`, a desktop file, shows files: `{ bus }`, `{ flag }` or null. */
export const selectorFor = (id) => SELECT[(id ?? '').replace(/\.desktop$/, '').toLowerCase()] ?? null;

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
 * outside of the portal. `view(uri)` shows a file on a system without a file manager.
 */
export function exportFileManager(bus, { launch, run, view, defaultApp = null }) {
    const usual = defaultApp ?? (() => folderProgram(Gio.AppInfo.get_default_for_type(FOLDER, false), Gio.AppInfo.get_all_for_type(FOLDER), chosen()));

    function show(method, uris, token) {
        const app = usual();
        if (!app) {
            view(uris[0]);
            return;
        }
        if (method === 'ShowFolders') {
            launch(app, uris.slice(0, FOLDERS), token);
            return;
        }
        const folders = () => launch(app, foldersOf(uris), token);
        const selector = selectorFor(app.get_id());
        // The command of an app from Flatpak is `flatpak`, which would take the option for itself.
        if (selector?.flag && GLib.path_get_basename(app.get_executable()) !== 'flatpak') {
            run([app.get_executable(), selector.flag, ...uris], app, token);
        } else if (selector?.bus) {
            bus.call(selector.bus, PATH, NAME, method, new GLib.Variant('(ass)', [uris, token]), null,
                Gio.DBusCallFlags.NONE, PATIENCE_MS, null, (_bus, res) => {
                    try {
                        bus.call_finish(res);
                    } catch (e) {
                        // At least the folder.
                        logError(e, `workspace-portal: ${selector.bus} did not show the files`);
                        folders();
                    }
                });
        } else {
            folders();
        }
    }

    return bus.register_object(PATH, manager, (_c, _sender, _path, _iface, method, params, invocation) => {
        const [uris, token] = params.deep_unpack();
        const good = uris.filter(isAddress).slice(0, FILES);
        if (good.length === 0) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs', 'No address of a file');
            return;
        }
        invocation.return_value(null);
        try {
            show(method, good, token.length <= 256 ? token : '');
        } catch (e) {
            logError(e, 'workspace-portal: the files could not be shown');
        }
    }, null, null);
}
